//! Independent, atomically replaced preferences shared by the CLI and server.
use crate::{
    application::request_routing::ConfiguredRequestRoutingPolicy,
    config::Config,
    domain::RequestPurpose,
    private_state::{atomic_bytes, lock_file},
};
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, fs::File, io::Read, path::Path, sync::Arc};

type Routing = Arc<ConfiguredRequestRoutingPolicy>;

fn file(purpose: RequestPurpose) -> &'static str {
    match purpose {
        RequestPurpose::Conversation => "active-provider",
        RequestPurpose::ActionReview => "active-classifier",
    }
}

pub(super) struct Choices {
    default: Routing,
    routes: BTreeMap<String, Routing>,
}

impl Choices {
    pub(super) fn new(config: &Config) -> Result<Self> {
        let default = Arc::new(config.routing());
        let configured = default
            .review_route
            .as_ref()
            .context("Invalid classifier route")?;
        let routes = config
            .providers
            .mappings()
            .map(|(id, _)| {
                let mut policy = config.routing_for(id);
                policy.review_route = if id == configured.provider {
                    Some(configured.clone())
                } else {
                    config.classifier_for(id, None).ok()
                };
                (id.to_owned(), Arc::new(policy))
            })
            .collect();
        Ok(Self { default, routes })
    }

    fn lookup(&self, name: &str, purpose: RequestPurpose) -> Result<Routing> {
        let policy = self.routes.get(name).with_context(|| {
            format!(
                "Unknown provider. Available: {}",
                self.routes.keys().cloned().collect::<Vec<_>>().join(", ")
            )
        })?;
        ensure!(
            purpose != RequestPurpose::ActionReview || policy.review_route.is_some(),
            "Configure classifier or sonnet under providers.{name}.models"
        );
        Ok(policy.clone())
    }

    pub(super) fn current(&self, root: &Path, purpose: RequestPurpose) -> Result<Routing> {
        let mut name = String::new();
        match File::open(root.join(file(purpose))) {
            Ok(file) => {
                file.take(65).read_to_string(&mut name)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(self.default.clone());
            }
            Err(error) => return Err(error.into()),
        }
        self.lookup(&name, purpose)
    }
}

pub async fn use_provider(
    store: super::Store,
    name: String,
    purpose: RequestPurpose,
) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let config = Config::load(store.root())?;
        config.validate()?;
        Choices::new(&config)?.lookup(&name, purpose)?;
        let _lock = lock_file(&store.root().join("provider.lock"))?;
        atomic_bytes(&store.root().join(file(purpose)), name.as_bytes())
    })
    .await?
}
