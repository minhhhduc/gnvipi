//! Postgres integration tests. Skipped unless `GNVIPI_TEST_DATABASE_URL` points
//! at a disposable database; CI provides one as a service container.

use std::env;

use gnvipi_security::keyring::Keyring;
use gnvipi_store::{run_migrations, KeyRecord, ModelRecord, PgStore, ProviderRecord, RoutingPrefs};
use postgres::{Client, NoTls};
use serde_json::json;

fn database_url() -> Option<String> {
    env::var("GNVIPI_TEST_DATABASE_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
}

fn migrated_client() -> Option<Client> {
    let url = database_url()?;
    let mut client = Client::connect(&url, NoTls).expect("connect");
    run_migrations(&mut client).expect("migrate");
    Some(client)
}

fn store() -> Option<PgStore> {
    let url = database_url()?;
    let mut store = PgStore::connect(&url).expect("store");
    store.migrate().expect("migrate");
    Some(store)
}

const USER: &str = "9f1c9a3e-0000-4000-8000-000000000001";
const OTHER_USER: &str = "9f1c9a3e-0000-4000-8000-000000000002";

fn ensure_user(client: &mut Client, id: &str, username: &str) {
    client
        .execute(
            "INSERT INTO users (id, username, password_hash, role)
             VALUES ($1::text::uuid, $2, 'x', 'user')
             ON CONFLICT (id) DO NOTHING",
            &[&id, &username],
        )
        .expect("user");
}

fn keyring(version: i32, previous: &[(i32, Vec<u8>)]) -> Keyring {
    Keyring::new(version, &[7u8; 32], previous).expect("keyring")
}

#[test]
fn migrations_apply_once_and_survive_reruns() {
    let Some(mut client) = migrated_client() else {
        return;
    };
    assert_eq!(run_migrations(&mut client).expect("rerun"), 0);
    let row = client
        .query_one("SELECT count(*) FROM schema_migrations", &[])
        .expect("count");
    let count: i64 = row.get(0);
    assert!(count >= 1);
}

#[test]
fn provider_key_model_round_trip_feeds_the_resolver() {
    let Some(mut store) = store() else {
        return;
    };
    let Some(mut client) = migrated_client() else {
        return;
    };
    ensure_user(&mut client, USER, "store-user");

    let provider_id = "store-provider-a";
    let mut provider = ProviderRecord::new(
        provider_id,
        "Store Provider",
        "openai-chat",
        "https://api.example.test/v1",
    );
    provider.max_concurrency = 7;
    provider.queue_timeout_ns = 5_000_000_000;
    store.upsert_provider(&provider).expect("provider");

    let key_id = "9f1c9a3e-0000-4000-8000-0000000000aa";
    let key = KeyRecord::new(key_id, provider_id, Some(USER.into()), "primary", "bearer");
    store
        .upsert_key(&key, Some("sk-secret-1234"), &keyring(1, &[]))
        .expect("key");

    let mut model = ModelRecord::new("store-chat", "gpt-upstream");
    model.fallbacks = vec!["store-backup".into()];
    model.fallback_statuses = vec![429, 503];
    store.upsert_model(key_id, &model).expect("model");
    store
        .upsert_model(key_id, &ModelRecord::new("store-backup", "backup-upstream"))
        .expect("backup");

    let before = store.config_version().expect("version");
    let snapshot = store.snapshot().expect("snapshot");
    assert!(snapshot.version >= before);

    let stored = snapshot
        .providers
        .iter()
        .find(|p| p.id == provider_id)
        .expect("provider row");
    assert_eq!(stored.max_concurrency, 7);
    assert_eq!(stored.queue_timeout_ns, 5_000_000_000);

    let stored_key = snapshot
        .keys
        .iter()
        .find(|k| k.id == key_id)
        .expect("key row");
    assert_eq!(stored_key.models.len(), 2);
    let decrypted = stored_key
        .decrypt_secret(&keyring(1, &[]))
        .expect("decrypt");
    assert_eq!(decrypted.as_deref(), Some("sk-secret-1234"));
    assert_eq!(stored_key.secret.as_ref().unwrap().last4, "1234");

    let resolver = snapshot.resolver_for(Some(USER));
    let route = resolver.resolve("store-chat").expect("resolve");
    assert_eq!(route.provider, provider_id);
    assert_eq!(route.upstream_model, "gpt-upstream");
    assert_eq!(route.fallback_statuses, vec![429, 503]);

    let fallbacks = gnvipi_dispatch::chain(&resolver, &route);
    assert_eq!(
        fallbacks
            .iter()
            .map(|r| r.alias.as_str())
            .collect::<Vec<_>>(),
        vec!["store-chat", "store-backup"]
    );

    // Scope is immutable: a shared key is a separate row.
    let shared_id = "9f1c9a3e-0000-4000-8000-0000000000ab";
    let shared = KeyRecord::new(shared_id, provider_id, None, "shared", "none");
    store
        .upsert_key(&shared, None, &keyring(1, &[]))
        .expect("shared key");
    store
        .upsert_model(
            shared_id,
            &ModelRecord::new("store-shared", "shared-upstream"),
        )
        .expect("shared model");

    let snapshot = store.snapshot().expect("snapshot 2");
    // Shared keys serve every scope; owned keys serve only their account.
    assert!(snapshot.resolver_for(None).resolve("store-shared").is_ok());
    assert!(snapshot.resolver_for(None).resolve("store-chat").is_err());
    assert!(snapshot
        .resolver_for(Some(OTHER_USER))
        .resolve("store-shared")
        .is_ok());
    assert!(snapshot
        .resolver_for(Some(OTHER_USER))
        .resolve("store-chat")
        .is_err());
    assert!(snapshot
        .resolver_for(Some(USER))
        .resolve("store-chat")
        .is_ok());
}

#[test]
fn credentials_decrypt_across_key_rotation() {
    let Some(mut store) = store() else {
        return;
    };
    let Some(mut client) = migrated_client() else {
        return;
    };
    ensure_user(&mut client, USER, "rotate-user");

    store
        .upsert_provider(&ProviderRecord::new(
            "store-provider-rotate",
            "Rotate",
            "anthropic-messages",
            "https://api.example.test",
        ))
        .expect("provider");
    let key_id = "9f1c9a3e-0000-4000-8000-0000000000bb";
    let key = KeyRecord::new(
        key_id,
        "store-provider-rotate",
        Some(USER.into()),
        "rotating",
        "bearer",
    );
    store
        .upsert_key(&key, Some("sk-old-secret"), &keyring(1, &[]))
        .expect("key");

    let rotated = keyring(2, &[(1, vec![7u8; 32])]);
    let snapshot = store.snapshot().expect("snapshot");
    let stored = snapshot.keys.iter().find(|k| k.id == key_id).unwrap();
    assert_eq!(stored.secret.as_ref().unwrap().key_version, 1);
    assert_eq!(
        stored.decrypt_secret(&rotated).unwrap().as_deref(),
        Some("sk-old-secret")
    );

    // Re-saving with the new keyring upgrades the stored version.
    store
        .upsert_key(&key, Some("sk-new-secret"), &rotated)
        .expect("rotate write");
    let snapshot = store.snapshot().expect("snapshot 2");
    let stored = snapshot.keys.iter().find(|k| k.id == key_id).unwrap();
    assert_eq!(stored.secret.as_ref().unwrap().key_version, 2);
    assert_eq!(
        stored.decrypt_secret(&rotated).unwrap().as_deref(),
        Some("sk-new-secret")
    );
}

#[test]
fn settings_and_routing_prefs_drive_virtual_models() {
    let Some(mut store) = store() else {
        return;
    };
    let Some(mut client) = migrated_client() else {
        return;
    };
    ensure_user(&mut client, USER, "prefs-user");

    store
        .set_setting(
            "automode",
            &json!({"model": "global-target", "chat_responses": true}),
        )
        .expect("automode");
    store
        .set_setting("cycle", &json!({"models": ["a", "b"]}))
        .expect("cycle");
    store
        .set_routing_prefs(
            USER,
            &RoutingPrefs {
                auto_model: "user-target".into(),
                cycle_models: vec!["user-a".into()],
            },
        )
        .expect("prefs");

    let snapshot = store.snapshot().expect("snapshot");
    assert_eq!(snapshot.settings.automode_model(), Some("global-target"));
    assert_eq!(snapshot.settings.cycle_models(), vec!["a", "b"]);
    let user = snapshot.virtual_models(Some(USER));
    assert_eq!(user.automode.as_deref(), Some("user-target"));
    assert_eq!(user.cycle, vec!["user-a"]);
}

#[test]
fn deletions_hide_and_cascade() {
    let Some(mut store) = store() else {
        return;
    };
    let Some(mut client) = migrated_client() else {
        return;
    };
    ensure_user(&mut client, USER, "delete-user");

    let provider_id = "store-provider-delete";
    store
        .upsert_provider(&ProviderRecord::new(
            provider_id,
            "Delete",
            "openai-responses",
            "https://api.example.test",
        ))
        .expect("provider");
    let key_id = "9f1c9a3e-0000-4000-8000-0000000000cc";
    store
        .upsert_key(
            &KeyRecord::new(key_id, provider_id, Some(USER.into()), "k", "bearer"),
            Some("sk-x"),
            &keyring(1, &[]),
        )
        .expect("key");
    store
        .upsert_model(key_id, &ModelRecord::new("delete-me", "up"))
        .expect("model");

    assert!(store
        .delete_model(key_id, "delete-me")
        .expect("delete model"));
    let snapshot = store.snapshot().expect("snapshot");
    assert!(snapshot
        .resolver_for(Some(USER))
        .resolve("delete-me")
        .is_err());

    store
        .set_model_hidden("some-catalog-model", true)
        .expect("hide");
    let snapshot = store.snapshot().expect("snapshot 2");
    assert!(
        snapshot
            .model_state
            .get("some-catalog-model")
            .unwrap()
            .hidden
    );

    store.delete_provider(provider_id).expect("delete provider");
    let snapshot = store.snapshot().expect("snapshot 3");
    assert!(snapshot.providers.iter().all(|p| p.id != provider_id));
    assert!(snapshot.keys.iter().all(|k| k.id != key_id));
}

#[test]
fn rejects_invalid_writes() {
    let Some(mut store) = store() else {
        return;
    };
    assert!(store.set_setting("unknown", &json!({})).is_err());
    assert!(store.set_setting("automode", &json!(1)).is_err());
    assert!(store
        .upsert_provider(&ProviderRecord::new("", "x", "openai-chat", "https://x"))
        .is_err());
    assert!(store
        .upsert_model(
            "9f1c9a3e-0000-4000-8000-00000000dead",
            &ModelRecord::new("m", "up")
        )
        .is_err());
}
