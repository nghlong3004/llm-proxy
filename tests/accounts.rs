use llm_proxy::{
    adapters::outbound::accounts::Store,
    domain::account::{Credential, SelectionError},
};
use std::collections::HashSet;

fn credential(subject: &str, workspace: &str) -> Credential {
    Credential {
        access_token: format!("access-{subject}"),
        refresh_token: format!("refresh-{subject}"),
        id_token: None,
        expires_at: u64::MAX,
        subject: subject.into(),
        account_id: workspace.into(),
        generation: String::new(),
    }
}

#[test]
fn login_requires_a_refresh_token() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut incomplete = credential("user", "workspace");
    incomplete.refresh_token.clear();
    assert!(store.login("personal", incomplete).is_err());
    assert!(store.list().unwrap().accounts.is_empty());
}

#[test]
fn users_in_same_workspace_are_distinct_and_relogin_updates_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let a = store.login("one", credential("user-a", "team")).unwrap();
    let b = store.login("two", credential("user-b", "team")).unwrap();
    assert_ne!(a.id, b.id);
    let again = store
        .login("renamed", credential("user-a", "team"))
        .unwrap();
    assert_eq!(a.id, again.id);
    assert_ne!(a.generation, again.generation);
    assert_eq!(store.list().unwrap().accounts.len(), 2);
}

#[test]
fn quota_failover_is_sticky_and_reset_does_not_steal_active_account() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let a = store.login("one", credential("a", "w")).unwrap();
    let b = store.login("two", credential("b", "w")).unwrap();
    let c = store.login("three", credential("c", "w")).unwrap();
    assert_eq!(
        store.select_at(&HashSet::new(), 100).unwrap().account.id,
        a.id
    );
    store.mark_quota_at(&a.id, &a.generation, 200, 100).unwrap();
    assert_eq!(
        store.select_at(&HashSet::new(), 100).unwrap().account.id,
        b.id
    );
    assert_eq!(
        store.select_at(&HashSet::new(), 201).unwrap().account.id,
        b.id
    );
    store.mark_quota_at(&b.id, &b.generation, 300, 201).unwrap();
    assert_eq!(
        store.select_at(&HashSet::new(), 201).unwrap().account.id,
        c.id
    );
}

#[test]
fn all_exhausted_returns_earliest_eligible_reset() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let a = store.login("one", credential("a", "w")).unwrap();
    let b = store.login("two", credential("b", "w")).unwrap();
    store.mark_quota_at(&a.id, &a.generation, 160, 100).unwrap();
    store.mark_quota_at(&b.id, &b.generation, 200, 100).unwrap();
    assert!(matches!(
        store.select_at(&HashSet::new(), 100),
        Err(SelectionError::Exhausted { retry_after: 60 })
    ));
}

#[test]
fn stale_refresh_and_quota_cannot_overwrite_relogin_or_resurrect_removal() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let a = store.login("one", credential("a", "w")).unwrap();
    let new = store.login("new", credential("a", "w")).unwrap();
    store.mark_quota_at(&a.id, &a.generation, 500, 100).unwrap();
    assert_eq!(
        store
            .select_at(&HashSet::new(), 100)
            .unwrap()
            .account
            .generation,
        new.generation
    );
    let mut stale = credential("a", "w");
    stale.access_token = "stale-refresh".into();
    let current = store
        .finish_refresh(&a.id, &a.generation, "access-a", stale)
        .unwrap();
    assert_eq!(current.generation, new.generation);
    store.remove(&a.id).unwrap();
    assert!(
        store
            .finish_refresh(&a.id, &a.generation, "access-a", credential("a", "w"))
            .is_err()
    );
    assert!(store.list().unwrap().accounts.is_empty());
}

#[test]
fn separate_store_handles_see_hot_changes_and_use_private_files() {
    let dir = tempfile::tempdir().unwrap();
    let one = Store::open(dir.path()).unwrap();
    let two = Store::open(dir.path()).unwrap();
    let a = one.login("one", credential("a", "w")).unwrap();
    assert_eq!(
        two.select_at(&HashSet::new(), 100).unwrap().account.id,
        a.id
    );
    two.remove(&a.id).unwrap();
    assert!(matches!(
        one.select_at(&HashSet::new(), 100),
        Err(SelectionError::NoAccounts)
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(dir.path().join("accounts.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

#[test]
fn account_selection_is_scoped_to_provider_and_concurrent_adds_are_not_lost() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let other = store
        .login_for("other", "other", credential("a", "w"))
        .unwrap();
    assert!(matches!(
        store.select_at(&HashSet::new(), 100),
        Err(SelectionError::NoAccounts)
    ));
    let mut threads = vec![];
    for i in 0..12 {
        let store = store.clone();
        threads.push(std::thread::spawn(move || {
            store
                .login(&format!("parallel-{i}"), credential(&format!("u{i}"), "w"))
                .unwrap()
        }));
    }
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(store.list().unwrap().accounts.len(), 13);
    assert_ne!(
        store.select_at(&HashSet::new(), 100).unwrap().account.id,
        other.id
    );
    assert_eq!(
        store
            .select_for_provider_at("other", &HashSet::new(), 100)
            .unwrap()
            .account
            .id,
        other.id
    );
}

#[test]
fn concurrent_logins_cannot_publish_the_same_name_across_providers() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let tickets = ["codex", "other"].map(|provider| store.begin_login(provider).unwrap());
    let jobs = tickets.map(|ticket| {
        let store = store.clone();
        std::thread::spawn(move || store.finish_login(ticket, "shared", credential("a", "w")))
    });
    let [first, second] = jobs.map(|job| job.join().unwrap());
    let (account, duplicate) = match (first, second) {
        (Ok(account), Err(error)) | (Err(error), Ok(account)) => (account, error),
        _ => panic!("exactly one account should claim the shared name"),
    };
    assert!(duplicate.to_string().contains("already in use"));
    assert_eq!(store.list().unwrap().accounts.len(), 1);
    assert_eq!(
        std::fs::read_dir(dir.path().join("credentials"))
            .unwrap()
            .count(),
        1
    );
    let renewed = store
        .login_for(&account.provider, "shared", credential("a", "w"))
        .unwrap();
    assert_eq!(renewed.id, account.id);
    assert_ne!(renewed.generation, account.generation);
}

#[test]
fn refresh_lock_serializes_separate_store_handles() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let a = store.login("one", credential("a", "w")).unwrap();
    let first = store.refresh_lock(&a.id).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        let _second = store.refresh_lock(&a.id).unwrap();
        tx.send(()).unwrap();
    });
    assert!(
        rx.recv_timeout(std::time::Duration::from_millis(30))
            .is_err()
    );
    drop(first);
    rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    thread.join().unwrap();
}

#[test]
fn older_oauth_completion_cannot_overwrite_newer_login_or_resurrect_removal() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let first = store.login("original", credential("a", "w")).unwrap();
    let old = store.begin_login("codex").unwrap();
    let new = store.begin_login("codex").unwrap();
    let current = store
        .finish_login(new, "newer", credential("a", "w"))
        .unwrap();
    assert!(
        store
            .finish_login(old, "older", credential("a", "w"))
            .is_err()
    );
    assert_eq!(
        store.lease(&first.id).unwrap().account.generation,
        current.generation
    );
    let pending = store.begin_login("codex").unwrap();
    store.remove(&first.id).unwrap();
    assert!(
        store
            .finish_login(pending, "removed", credential("a", "w"))
            .is_err()
    );
    assert!(store.list().unwrap().accounts.is_empty());
    // A fresh, explicit login after removal may add that identity again.
    assert!(store.login("again", credential("a", "w")).is_ok());
}

#[test]
fn relogin_removes_superseded_files_without_invalidating_in_memory_lease() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let account = store.login("old", credential("a", "w")).unwrap();
    let old = store.lease(&account.id).unwrap();
    let obsolete = dir
        .path()
        .join("credentials")
        .join(format!("{}-{}.json", account.id, account.generation));
    let mut replacement = credential("a", "w");
    replacement.access_token = "new-access".into();
    let current = store.login("new", replacement).unwrap();
    assert!(
        !obsolete.exists(),
        "old plaintext credentials must be removed"
    );
    assert_eq!(
        std::fs::read_dir(dir.path().join("credentials"))
            .unwrap()
            .count(),
        1
    );
    assert_eq!(old.credential.access_token, "access-a");
    assert_eq!(
        store.lease(&current.id).unwrap().credential.access_token,
        "new-access"
    );
}

#[test]
fn published_login_survives_cleanup_failure_and_next_login_retries_maintenance() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let account = store.login("old", credential("a", "w")).unwrap();
    let blocker = dir
        .path()
        .join("credentials")
        .join(format!("{}-obsolete.json", account.id));
    std::fs::create_dir(&blocker).unwrap();
    let published = store.login("published", credential("a", "w")).unwrap();
    assert_eq!(
        store.lease(&account.id).unwrap().account.generation,
        published.generation
    );
    std::fs::remove_dir(blocker).unwrap();
    store
        .login("maintenance retry", credential("a", "w"))
        .unwrap();
    assert_eq!(
        std::fs::read_dir(dir.path().join("credentials"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn generation_snapshot_distinguishes_mutation_from_corrupt_or_missing_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let selected = store.login("selected", credential("a", "w")).unwrap();
    let current = store.login("current", credential("a", "w")).unwrap();
    assert!(
        store
            .lease_for_generation(&selected.id, &selected.generation)
            .unwrap()
            .is_none()
    );
    let path = dir
        .path()
        .join("credentials")
        .join(format!("{}-{}.json", current.id, current.generation));
    std::fs::write(&path, b"invalid json").unwrap();
    assert!(
        store
            .lease_for_generation(&current.id, &current.generation)
            .is_err()
    );
    std::fs::remove_file(path).unwrap();
    assert!(
        store
            .lease_for_generation(&current.id, &current.generation)
            .is_err()
    );
    store.remove(&current.id).unwrap();
    assert!(
        store
            .lease_for_generation(&current.id, &current.generation)
            .unwrap()
            .is_none()
    );
}

#[test]
fn malformed_registry_generation_remains_a_storage_error() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let selected = store.login("a", credential("a", "w")).unwrap();
    let path = dir.path().join("accounts.json");
    let mut registry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    registry["accounts"][0]["generation"] = serde_json::json!("invalid generation");
    std::fs::write(path, serde_json::to_vec(&registry).unwrap()).unwrap();
    assert!(
        store
            .lease_for_generation(&selected.id, &selected.generation)
            .is_err()
    );
}

#[test]
fn concurrent_quota_reports_preserve_longest_reset_and_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let a = store.login("a", credential("a", "w")).unwrap();
    store.mark_quota_at(&a.id, &a.generation, 500, 100).unwrap();
    store.mark_quota_at(&a.id, &a.generation, 200, 100).unwrap();
    assert!(matches!(
        store.select_at(&HashSet::new(), 100),
        Err(SelectionError::Exhausted { retry_after: 400 })
    ));
    store.mark_needs_login(&a.id, &a.generation).unwrap();
    store.mark_quota_at(&a.id, &a.generation, 600, 100).unwrap();
    assert!(matches!(
        store.select_at(&HashSet::new(), 100),
        Err(SelectionError::NoAccounts)
    ));
}
