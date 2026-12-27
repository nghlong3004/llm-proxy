//! Resolve aliases and select a provider before normalizing its model and options.
use crate::{
    domain::{GenerationRequest, RequestPurpose, error::ProxyError},
    ports::request_routing::{ModelRules, RequestRoute, RequestRoutingPolicy, RouteOptions},
};
use anyhow::{Context, Result, bail};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

#[derive(Clone, Debug, Default)]
pub struct ModelPolicy {
    /// A direct ID can be registered by multiple upstreams.
    pub providers: BTreeSet<String>,
    pub search_model: Option<String>,
}

/// Runtime routing contains no listener settings, endpoint URLs or credentials.
pub struct ConfiguredRequestRoutingPolicy {
    pub default_provider: String,
    pub aliases: BTreeMap<String, String>,
    pub models: BTreeMap<String, ModelPolicy>,
    pub review_route: Option<RequestRoute>,
    pub(crate) review_inputs: BTreeSet<String>,
    pub rules: &'static [ModelRules],
}

impl ConfiguredRequestRoutingPolicy {
    fn base_model<'a>(&self, id: &'a str) -> &'a str {
        self.rules
            .iter()
            .map(|rules| (rules.base_model)(id))
            .find(|&base| base != id)
            .unwrap_or(id)
    }

    /// Recognize aliases and registered models without provider capability or account checks.
    pub fn recognize_model(&self, requested: &str) -> Result<()> {
        self.model_target(requested).map(|_| ())
    }

    pub(crate) fn recognize_input(&self, request: &GenerationRequest) -> Result<()> {
        if request.purpose == RequestPurpose::ActionReview {
            let id = request.model.strip_suffix("[1m]").unwrap_or(&request.model);
            let base = self.base_model(id);
            if self.review_inputs.contains(id)
                || self.review_inputs.contains(base)
                || claude_family(id).is_some_and(|name| self.review_inputs.contains(name))
            {
                return Ok(());
            }
        }
        self.recognize_model(&request.model)
    }

    fn model_target<'a>(&'a self, requested: &'a str) -> Result<Cow<'a, str>> {
        let requested = requested.strip_suffix("[1m]").unwrap_or(requested);
        let base = self.base_model(requested);
        if let Some(target) = self.aliases.get(requested) {
            Ok(Cow::Borrowed(target))
        } else if self.is_registered(requested) {
            Ok(Cow::Borrowed(requested))
        } else if let Some(family) = claude_family(requested) {
            self.aliases
                .get(family)
                .map(|target| Cow::Borrowed(target.as_str()))
                .with_context(|| {
                    format!(
                        "Missing Claude model alias '{family}' in [providers.{}.models]",
                        self.default_provider
                    )
                })
        } else if base != requested
            && let Some(target) = self.aliases.get(base)
        {
            let suffix = &requested[base.len()..];
            Ok(Cow::Owned(format!("{}{suffix}", self.base_model(target))))
        } else if (base != requested && self.is_registered(base))
            || self.rules.iter().any(|rules| (rules.accepts)(requested))
        {
            Ok(Cow::Borrowed(requested))
        } else {
            bail!("Unknown model '{requested}'; use GET /v1/models or configure a model alias")
        }
    }

    /// Accepting a direct model ID does not make it safe to log.
    pub(crate) fn diagnostic_model<'a>(&self, requested: &'a str) -> Option<&'a str> {
        if requested.len() > 128 {
            return None;
        }
        let id = requested.strip_suffix("[1m]").unwrap_or(requested);
        let known = self.is_registered(id) || self.is_registered(self.base_model(id));
        let family = claude_family(id).is_some_and(|family| {
            id == family
                || id
                    .strip_prefix("claude-")
                    .and_then(|s| s.strip_prefix(family))
                    .and_then(|s| s.strip_prefix('-'))
                    .is_some_and(|version| {
                        version.split(['-', '.']).all(|part| {
                            (1..=8).contains(&part.len())
                                && part.bytes().all(|b| b.is_ascii_digit())
                        })
                    })
        });
        (known || family).then_some(requested)
    }

    fn is_registered(&self, id: &str) -> bool {
        self.models.contains_key(id)
            || self.aliases.contains_key(id)
            || self.aliases.values().any(|target| target == id)
    }

    /// Resolve the final provider before applying provider-specific model normalization.
    pub fn resolve_route(
        &self,
        requested: &str,
        provider_override: Option<&str>,
    ) -> Result<RequestRoute> {
        let target = self.model_target(requested)?;
        let target = target.as_ref();
        let policy = self
            .models
            .get(target)
            .or_else(|| self.models.get(self.base_model(target)));
        let provider = match (provider_override, policy) {
            (Some(provider), _) => provider,
            (None, Some(policy)) if !policy.providers.contains(&self.default_provider) => {
                if policy.providers.len() > 1 {
                    bail!("Ambiguous model ID. Select one of its providers with llm-proxy use");
                }
                policy.providers.first().context("Missing model provider")?
            }
            (None, _) => &self.default_provider,
        };
        if provider.trim().is_empty() || target.trim().is_empty() {
            bail!("Request route provider and model must not be empty");
        }
        if let Some(rules) = self.rules.iter().find(|rules| rules.provider == provider) {
            return Ok((rules.resolve)(
                target,
                policy.and_then(|policy| policy.search_model.as_deref()),
            ));
        }
        Ok(RequestRoute {
            provider: provider.into(),
            model: target.into(),
            options: RouteOptions::Standard,
        })
    }

    pub fn catalog(&self) -> BTreeSet<String> {
        let mut models = BTreeSet::new();
        models.extend(self.aliases.keys().cloned());
        models.extend(self.aliases.values().cloned());
        models.extend(self.models.keys().cloned());
        models
    }
}

fn claude_family(id: &str) -> Option<&'static str> {
    ["haiku", "sonnet", "opus", "fable"]
        .into_iter()
        .find(|family| {
            id == *family
                || id
                    .strip_prefix("claude-")
                    .and_then(|suffix| suffix.split_once('-'))
                    .is_some_and(|(head, _)| head == *family)
        })
}

impl RequestRoutingPolicy for ConfiguredRequestRoutingPolicy {
    fn route(&self, request: &GenerationRequest) -> Result<RequestRoute, ProxyError> {
        if request.purpose == RequestPurpose::ActionReview {
            return self
                .review_route
                .clone()
                .ok_or_else(|| ProxyError::invalid("Classifier route unavailable"));
        }
        self.resolve_route(&request.model, None)
            .map_err(|error| ProxyError::invalid(error.to_string()).with_code("unknown_model"))
    }
}
