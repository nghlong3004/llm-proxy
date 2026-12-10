//! Process-local affinity for explicitly identified Codex Responses threads.
use super::WorkPermit;
use crate::{
    domain::{
        GenerationRequest, RequestContext, RequestPurpose,
        account::{AccountSnapshot, SelectionError},
        time::now,
    },
    ports::{
        account_repository::{AccountAffinity, InferenceAccountRepository},
        request_routing::RequestRoute,
    },
};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(30 * 60);
const MAX_PUBLISH_WAIT: Duration = Duration::from_millis(100);
const MAX_BINDINGS: usize = 1024;
// Unbound observations let concurrent requests compare-and-publish without displacing
// a successful binding merely because a new request arrived.
const MAX_SLOTS: usize = MAX_BINDINGS + 64;

#[derive(Eq, Hash, PartialEq)]
pub(super) struct Key {
    provider: String,
    model: String,
    session: String,
}

impl Key {
    pub(super) fn new(
        request: &GenerationRequest,
        context: &RequestContext,
        route: &RequestRoute,
    ) -> Option<Self> {
        if route.provider != "codex"
            || request.transcript.is_none()
            || request.purpose != RequestPurpose::Conversation
        {
            return None;
        }
        let session = context.session_id.as_ref()?;
        if session.is_empty() || session.len() > 256 {
            return None;
        }
        Some(Self {
            provider: route.provider.clone(),
            model: route.model.clone(),
            session: session.clone(),
        })
    }
}

#[derive(Default)]
pub(super) struct Cache {
    entries: Mutex<HashMap<Arc<Key>, Entry>>,
}

#[derive(Default)]
struct Entry {
    version: Arc<()>,
    binding: Option<Binding>,
}

impl Entry {
    fn expired(&self, time: Instant) -> bool {
        self.binding.as_ref().is_some_and(|b| b.expires_at <= time)
    }
}

struct Binding {
    target: Arc<AccountAffinity>,
    expires_at: Instant,
}

pub(super) struct Observation {
    cache: Arc<Cache>,
    key: Arc<Key>,
    version: Arc<()>,
    preferred: Option<Arc<AccountAffinity>>,
}

impl Cache {
    /// Called only by a blocking selection job.
    pub(super) fn observe(self: &Arc<Self>, key: Key, time: Instant) -> Option<Observation> {
        let mut entries = self.entries.lock().ok()?;
        if entries.len() >= MAX_SLOTS {
            entries.retain(|_, entry| {
                !entry.expired(time)
                    && (entry.binding.is_some() || Arc::strong_count(&entry.version) > 1)
            });
            if entries.len() >= MAX_SLOTS && !entries.contains_key(&key) {
                return None;
            }
        }
        let key = Arc::new(key);
        let entry = entries.entry(key.clone()).or_default();
        if entry.expired(time) {
            *entry = Entry::default();
        }
        Some(Observation {
            cache: self.clone(),
            key,
            version: entry.version.clone(),
            preferred: entry.binding.as_ref().map(|b| b.target.clone()),
        })
    }
}

impl Observation {
    /// Invalidate only the binding this request actually saw. The new vacant slot
    /// allows this request to publish a successful fallback if it still wins the race.
    fn invalidate(&mut self) {
        if self.preferred.take().is_none() {
            return;
        }
        if let Ok(mut entries) = self.cache.entries.lock()
            && let Some(entry) = entries.get_mut(&self.key)
            && Arc::ptr_eq(&entry.version, &self.version)
        {
            *entry = Entry::default();
            self.version = entry.version.clone();
        }
    }

    fn publish(&self, target: Arc<AccountAffinity>, time: Instant) {
        let Ok(mut entries) = self.cache.entries.lock() else {
            return;
        };
        let Some(entry) = entries.get(&self.key) else {
            return;
        };
        if !Arc::ptr_eq(&entry.version, &self.version) || entry.expired(time) {
            return;
        }
        if entry.binding.is_none() && entries.len() >= MAX_BINDINGS {
            let mut bound = 0;
            let oldest = entries
                .iter()
                .filter_map(|(key, entry)| {
                    let binding = entry.binding.as_ref()?;
                    bound += 1;
                    Some((key, binding.expires_at))
                })
                .min_by_key(|(_, expires_at)| *expires_at)
                .map(|(key, _)| key.clone());
            if bound >= MAX_BINDINGS
                && let Some(oldest) = oldest
            {
                entries.remove(&oldest);
            }
        }
        entries.insert(
            self.key.clone(),
            Entry {
                version: Arc::new(()),
                binding: Some(Binding {
                    target,
                    expires_at: time + TTL,
                }),
            },
        );
    }
}

pub(super) struct SelectedAccount {
    pub(super) account: AccountSnapshot,
    pub(super) affinity: Option<SelectedAffinity>,
}

impl SelectedAccount {
    /// A failed preferred lookup cannot bypass the ordinary locked selection or turn
    /// a storage error into an account-change signal.
    pub(super) fn select(
        store: &dyn InferenceAccountRepository,
        provider: &str,
        excluded: &HashSet<String>,
        observation: Option<Observation>,
    ) -> Result<Self, SelectionError> {
        let time = now();
        let Some(mut observation) = observation else {
            return store
                .select_for_provider_at(provider, excluded, time)
                .map(|account| Self {
                    account,
                    affinity: None,
                });
        };
        let selected = store.select_with_affinity_at(
            provider,
            excluded,
            time,
            observation.preferred.as_deref(),
        );
        match &selected {
            Ok(selected) if selected.preferred => {}
            Err(SelectionError::Storage(_)) => {}
            _ => observation.invalidate(),
        }
        let selected = selected?;
        Ok(Self {
            account: selected.account,
            affinity: selected
                .manual_selection_revision
                .map(|manual_selection_revision| SelectedAffinity {
                    observation,
                    manual_selection_revision,
                }),
        })
    }
}

pub(super) struct SelectedAffinity {
    observation: Observation,
    manual_selection_revision: u64,
}

impl SelectedAffinity {
    pub(super) fn invalidate(mut self) -> Observation {
        self.observation.invalidate();
        self.observation
    }

    pub(super) async fn publish(
        self,
        store: Arc<dyn InferenceAccountRepository>,
        account: &AccountSnapshot,
        permit: WorkPermit,
    ) {
        let target = Arc::new(AccountAffinity {
            identity: account.identity(),
            manual_selection_revision: self.manual_selection_revision,
        });
        let status_revision = account.status_revision;
        let deadline = Instant::now() + MAX_PUBLISH_WAIT;
        let task = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if Instant::now() >= deadline {
                return Ok(());
            }
            store.publish_if_affinity_eligible(&target, status_revision, &mut || {
                let time = Instant::now();
                if time < deadline {
                    self.observation.publish(target.clone(), time);
                }
            })
        });
        match tokio::time::timeout(MAX_PUBLISH_WAIT, task).await {
            Ok(Ok(Ok(()))) | Err(_) => {}
            _ => tracing::warn!(event = "session_affinity_publish_failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::account::AccountIdentity;

    fn key(session: impl ToString) -> Key {
        Key {
            provider: "codex".into(),
            model: "canonical".into(),
            session: session.to_string(),
        }
    }

    fn target(id: &str) -> Arc<AccountAffinity> {
        Arc::new(AccountAffinity {
            identity: AccountIdentity {
                provider: "codex".into(),
                id: id.into(),
                subject: "user".into(),
                workspace: "workspace".into(),
                generation: "generation".into(),
            },
            manual_selection_revision: 0,
        })
    }

    #[test]
    fn expiry_is_not_refreshed_by_reads_or_late_completions() {
        let cache = Arc::new(Cache::default());
        let start = Instant::now();
        let initial = cache.observe(key("thread"), start).unwrap();
        initial.publish(target("old"), start);
        let early = cache.observe(key("thread"), start + TTL / 2).unwrap();
        assert!(early.preferred.is_some());
        early.publish(target("old"), start + TTL);
        let expired = cache.observe(key("thread"), start + TTL).unwrap();
        assert!(expired.preferred.is_none());
    }

    #[test]
    fn stale_invalidation_and_publication_cannot_replace_a_newer_binding() {
        let cache = Arc::new(Cache::default());
        let time = Instant::now();
        cache
            .observe(key("thread"), time)
            .unwrap()
            .publish(target("old"), time);
        let mut stale = cache.observe(key("thread"), time).unwrap();
        let mut rebound = cache.observe(key("thread"), time).unwrap();
        rebound.invalidate();
        rebound.publish(target("new"), time);
        stale.invalidate();
        stale.publish(target("old"), time);
        let selected = cache.observe(key("thread"), time).unwrap();
        assert_eq!(selected.preferred.unwrap().identity.id, "new");
    }

    #[test]
    fn capacity_evicts_the_earliest_expiring_binding() {
        let cache = Arc::new(Cache::default());
        let start = Instant::now();
        let target = target("account");
        for i in 0..=MAX_BINDINGS {
            let time = start + Duration::from_millis(i as u64);
            cache
                .observe(key(i), time)
                .unwrap()
                .publish(target.clone(), time);
        }
        let time = start + Duration::from_secs(2);
        assert!(cache.observe(key(0), time).unwrap().preferred.is_none());
        assert!(cache.observe(key(1), time).unwrap().preferred.is_some());
    }
}
