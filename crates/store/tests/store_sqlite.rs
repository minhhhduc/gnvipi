//! Store tests on the same SQLite dialect D1 runs.

use gnvipi_security::keyring::Keyring;
use gnvipi_store::Database;
use gnvipi_store::{
    config_version, delete_model, delete_provider, set_model_hidden, set_routing_prefs,
    prune, set_setting, snapshot as read_snapshot, upsert_key, upsert_model, upsert_provider, KeyRecord,
    ModelRecord, PruneWindow, ProviderRecord, RoutingPrefs, SqlValue, SqliteDb,
};
use serde_json::json;

fn keyring(version: i32, previous: &[(i32, Vec<u8>)]) -> Keyring {
    Keyring::new(version, &[7u8; 32], previous).expect("keyring")
}

const USER: &str = "9f1c9a3e-0000-4000-8000-000000000001";

async fn db() -> SqliteDb {
    let db = SqliteDb::memory().expect("schema");
    db.execute(
        "INSERT INTO users (id, username, password_hash, role)
         VALUES (?1, 'store-user', 'x', 'superuser')",
        &[USER.into()],
    )
    .await
    .expect("user");
    db
}

fn provider(id: &str) -> ProviderRecord {
    let mut provider = ProviderRecord::new(id, id, "openai-chat", "https://api.example.test/v1");
    provider.max_concurrency = 7;
    provider.queue_timeout_ns = 5_000_000_000;
    provider
}

#[tokio::test(flavor = "current_thread")]
async fn provider_key_model_round_trip_feeds_the_resolver() {
    let db = db().await;
    upsert_provider(&db, &provider("store-provider-a"))
        .await
        .expect("provider");

    let key_id = "9f1c9a3e-0000-4000-8000-0000000000aa";
    let key = KeyRecord::new(
        key_id,
        "store-provider-a",
        Some(USER.into()),
        "primary",
        "bearer",
    );
    upsert_key(&db, &key, Some("sk-secret-1234"), &keyring(1, &[]))
        .await
        .expect("key");

    let mut model = ModelRecord::new("store-chat", "gpt-upstream");
    model.fallbacks = vec!["store-backup".into()];
    model.fallback_statuses = vec![429, 503];
    upsert_model(&db, key_id, &model).await.expect("model");
    upsert_model(
        &db,
        key_id,
        &ModelRecord::new("store-backup", "backup-upstream"),
    )
    .await
    .expect("backup");

    let before = config_version(&db).await.expect("version");
    let snapshot = read_snapshot(&db).await.expect("snapshot");
    assert!(snapshot.version >= before);

    let stored = snapshot
        .providers
        .iter()
        .find(|p| p.id == "store-provider-a")
        .expect("provider");
    assert_eq!(stored.max_concurrency, 7);
    assert_eq!(stored.queue_timeout_ns, 5_000_000_000);

    let stored_key = snapshot.keys.iter().find(|k| k.id == key_id).expect("key");
    assert_eq!(stored_key.models.len(), 2);
    assert_eq!(
        stored_key
            .decrypt_secret(&keyring(1, &[]))
            .unwrap()
            .as_deref(),
        Some("sk-secret-1234")
    );
    assert_eq!(stored_key.secret.as_ref().unwrap().last4, "1234");

    let resolver = snapshot.resolver_for(Some(USER));
    let route = resolver.resolve("store-chat").expect("resolve");
    assert_eq!(route.provider, "store-provider-a");
    assert_eq!(route.upstream_model, "gpt-upstream");
    assert_eq!(route.fallback_statuses, vec![429, 503]);
    let chain: Vec<String> = gnvipi_dispatch::chain(&resolver, &route)
        .into_iter()
        .map(|r| r.alias)
        .collect();
    assert_eq!(chain, vec!["store-chat", "store-backup"]);

    // Shared keys are a separate scope and serve every account.
    let shared = KeyRecord::new(
        "9f1c9a3e-0000-4000-8000-0000000000ab",
        "store-provider-a",
        None,
        "shared",
        "none",
    );
    upsert_key(&db, &shared, None, &keyring(1, &[]))
        .await
        .expect("shared");
    upsert_model(
        &db,
        "9f1c9a3e-0000-4000-8000-0000000000ab",
        &ModelRecord::new("store-shared", "shared-upstream"),
    )
    .await
    .expect("shared model");

    let snapshot = read_snapshot(&db).await.expect("snapshot 2");
    assert!(snapshot.resolver_for(None).resolve("store-shared").is_ok());
    assert!(snapshot.resolver_for(None).resolve("store-chat").is_err());
    assert!(snapshot
        .resolver_for(Some(USER))
        .resolve("store-chat")
        .is_ok());
}

#[tokio::test(flavor = "current_thread")]
async fn credentials_decrypt_across_key_rotation() {
    let db = db().await;
    upsert_provider(&db, &provider("store-provider-rotate"))
        .await
        .expect("provider");
    let key_id = "9f1c9a3e-0000-4000-8000-0000000000bb";
    let key = KeyRecord::new(
        key_id,
        "store-provider-rotate",
        Some(USER.into()),
        "rotating",
        "bearer",
    );
    upsert_key(&db, &key, Some("sk-old-secret"), &keyring(1, &[]))
        .await
        .expect("key");

    let rotated = keyring(2, &[(1, vec![7u8; 32])]);
    let snapshot = read_snapshot(&db).await.expect("snapshot");
    let stored = snapshot.keys.iter().find(|k| k.id == key_id).unwrap();
    assert_eq!(stored.secret.as_ref().unwrap().key_version, 1);
    assert_eq!(
        stored.decrypt_secret(&rotated).unwrap().as_deref(),
        Some("sk-old-secret")
    );

    upsert_key(&db, &key, Some("sk-new-secret"), &rotated)
        .await
        .expect("rotate write");
    let snapshot = read_snapshot(&db).await.expect("snapshot 2");
    let stored = snapshot.keys.iter().find(|k| k.id == key_id).unwrap();
    assert_eq!(stored.secret.as_ref().unwrap().key_version, 2);
    assert_eq!(
        stored.decrypt_secret(&rotated).unwrap().as_deref(),
        Some("sk-new-secret")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn settings_and_routing_prefs_drive_virtual_models() {
    let db = db().await;
    set_setting(
        &db,
        "automode",
        &json!({"model": "global-target", "chat_responses": true}),
    )
    .await
    .expect("automode");
    set_setting(&db, "cycle", &json!({"models": ["a", "b"]}))
        .await
        .expect("cycle");
    set_routing_prefs(
        &db,
        USER,
        &RoutingPrefs {
            auto_model: "user-target".into(),
            cycle_models: vec!["user-a".into()],
        },
    )
    .await
    .expect("prefs");

    let snapshot = read_snapshot(&db).await.expect("snapshot");
    assert_eq!(snapshot.settings.automode_model(), Some("global-target"));
    assert_eq!(snapshot.settings.cycle_models(), vec!["a", "b"]);
    let user = snapshot.virtual_models(Some(USER));
    assert_eq!(user.automode.as_deref(), Some("user-target"));
    assert_eq!(user.cycle, vec!["user-a"]);
    let anonymous = snapshot.virtual_models(None);
    assert_eq!(anonymous.automode.as_deref(), Some("global-target"));
}

#[tokio::test(flavor = "current_thread")]
async fn deletions_hide_and_cascade() {
    let db = db().await;
    upsert_provider(&db, &provider("store-provider-delete"))
        .await
        .expect("provider");
    let key_id = "9f1c9a3e-0000-4000-8000-0000000000cc";
    upsert_key(
        &db,
        &KeyRecord::new(
            key_id,
            "store-provider-delete",
            Some(USER.into()),
            "k",
            "bearer",
        ),
        Some("sk-x"),
        &keyring(1, &[]),
    )
    .await
    .expect("key");
    upsert_model(&db, key_id, &ModelRecord::new("delete-me", "up"))
        .await
        .expect("model");

    assert!(delete_model(&db, key_id, "delete-me")
        .await
        .expect("delete model"));
    let snapshot = read_snapshot(&db).await.expect("snapshot");
    assert!(snapshot
        .resolver_for(Some(USER))
        .resolve("delete-me")
        .is_err());

    set_model_hidden(&db, "some-catalog-model", true)
        .await
        .expect("hide");
    let snapshot = read_snapshot(&db).await.expect("snapshot 2");
    assert!(
        snapshot
            .model_state
            .get("some-catalog-model")
            .unwrap()
            .hidden
    );

    delete_provider(&db, "store-provider-delete")
        .await
        .expect("delete provider");
    let snapshot = read_snapshot(&db).await.expect("snapshot 3");
    assert!(snapshot
        .providers
        .iter()
        .all(|p| p.id != "store-provider-delete"));
    assert!(snapshot.keys.iter().all(|k| k.id != key_id));
}

#[tokio::test(flavor = "current_thread")]
async fn config_version_bumps_on_every_mutation() {
    let db = db().await;
    let start = config_version(&db).await.expect("version");
    upsert_provider(&db, &provider("version-provider"))
        .await
        .expect("provider");
    let after = config_version(&db).await.expect("version");
    assert!(after > start);
    set_setting(
        &db,
        "search",
        &json!({"url": "https://search.example/?q={query}"}),
    )
    .await
    .expect("search");
    assert!(config_version(&db).await.unwrap() > after);
}

#[tokio::test(flavor = "current_thread")]
async fn rejects_invalid_writes_and_enforces_scope() {
    let db = db().await;
    assert!(set_setting(&db, "unknown", &json!({})).await.is_err());
    assert!(set_setting(&db, "automode", &json!(1)).await.is_err());
    assert!(upsert_provider(
        &db,
        &ProviderRecord::new("", "x", "openai-chat", "https://x")
    )
    .await
    .is_err());

    upsert_provider(&db, &provider("scope-provider"))
        .await
        .expect("provider");
    let key_id = "9f1c9a3e-0000-4000-8000-0000000000dd";
    upsert_key(
        &db,
        &KeyRecord::new(key_id, "scope-provider", Some(USER.into()), "k", "bearer"),
        Some("sk"),
        &keyring(1, &[]),
    )
    .await
    .expect("key");

    // Scope is immutable.
    assert!(db
        .execute(
            "UPDATE provider_keys SET owner_id = NULL WHERE id = ?1",
            &[key_id.into()],
        )
        .await
        .is_err());

    // key_models scope must match its key.
    assert!(db
        .execute(
            "INSERT INTO key_models (key_id, provider_id, owner_id, alias, upstream_model)
             VALUES (?1, 'other-provider', NULL, 'bad', 'up')",
            &[key_id.into()],
        )
        .await
        .is_err());

    // Root account is protected.
    db.execute(
        "INSERT INTO users (id, username, password_hash, role, status)
         VALUES ('root-id', 'gnvipi', 'x', 'root', 'active')",
        &[],
    )
    .await
    .expect("root");
    assert!(db
        .execute("UPDATE users SET role = 'admin' WHERE id = 'root-id'", &[])
        .await
        .is_err());
    assert!(db
        .execute("DELETE FROM users WHERE id = 'root-id'", &[])
        .await
        .is_err());

    // The last active superuser cannot be removed or demoted.
    let single = SqliteDb::memory().expect("db");
    single
        .execute(
            "INSERT INTO users (id, username, password_hash, role, status)
             VALUES ('only', 'only-user', 'x', 'superuser', 'active')",
            &[],
        )
        .await
        .expect("superuser");
    assert!(single
        .execute("UPDATE users SET role = 'user' WHERE id = 'only'", &[])
        .await
        .is_err());
    assert!(single
        .execute("DELETE FROM users WHERE id = 'only'", &[])
        .await
        .is_err());
    let _ = SqlValue::Null;
}

#[tokio::test(flavor = "current_thread")]
async fn stats_ring_keeps_the_newest_two_hundred() {
    let db = db().await;
    for index in 0..250i64 {
        gnvipi_store::record_stats(
            &db,
            &gnvipi_store::StatsEvent {
                ts_ms: index * 1_000,
                ts: gnvipi_store::iso_from_ms(index * 1_000),
                model: "m".into(),
                input_tokens: 1,
                output_tokens: 2,
                ms: 3,
                ttfb_ms: 1,
                streamed: index % 2 == 0,
                error: None,
            },
        )
        .await
        .expect("record");
    }
    let rows = gnvipi_store::recent_stats(&db, 200).await.expect("recent");
    assert_eq!(rows.len(), 200);
    assert_eq!(rows.first().unwrap().ts_ms, 50_000);
    assert_eq!(rows.last().unwrap().ts_ms, 249_000);
}

#[tokio::test]
async fn prune_drops_stale_rows_and_keeps_current_ones() {
    let db = db().await;
    let execute = |sql: &'static str| {
        let db = &db;
        async move { db.execute(sql, &[]).await.expect("insert") }
    };
    execute(
        "INSERT INTO login_attempts (ts, username, success) VALUES
           ('2020-01-01T00:00:00.000Z', 'old', 0),
           ('2030-01-01T00:00:00.000Z', 'new', 0)",
    )
    .await;
    execute(
        "INSERT INTO audit_log (ts, actor_type, action, target_type) VALUES
           ('2020-01-01T00:00:00.000Z', 'system', 'old.event', 'token'),
           ('2030-01-01T00:00:00.000Z', 'system', 'new.event', 'token')",
    )
    .await;
    execute(
        "INSERT INTO api_tokens (id, user_id, kind, name, token_prefix, token_hash, revoked_at) VALUES
           ('tok-old', '9f1c9a3e-0000-4000-8000-000000000001', 'gateway', 'old', 'gw_old', hex(zeroblob(32)), '2020-01-01T00:00:00.000Z'),
           ('tok-new', '9f1c9a3e-0000-4000-8000-000000000001', 'gateway', 'new', 'gw_new', hex(zeroblob(31)) || 'ff', '2030-01-01T00:00:00.000Z')",
    )
    .await;
    execute(
        "INSERT INTO sessions (token_hash, user_id, created_at, last_seen_at, expires_at, revoked_at) VALUES
           (hex(zeroblob(32)), '9f1c9a3e-0000-4000-8000-000000000001', '2020-01-01T00:00:00.000Z', '2020-01-01T00:00:00.000Z', '2030-01-01T00:00:00.000Z', NULL),
           (hex(zeroblob(31)) || 'cc', '9f1c9a3e-0000-4000-8000-000000000001', '2029-01-01T00:00:00.000Z', '2029-01-01T00:00:00.000Z', '2030-01-01T00:00:00.000Z', NULL)",
    )
    .await;

    let report = prune(
        &db,
        &PruneWindow {
            now: "2025-01-01T00:00:00.000Z",
            idle_before: "2025-01-01T00:00:00.000Z",
            attempts_before: "2025-01-01T00:00:00.000Z",
            audit_before: "2025-01-01T00:00:00.000Z",
            revoked_tokens_before: "2025-01-01T00:00:00.000Z",
            audit_max_rows: 5000,
            audit_floor: "2025-01-01T00:00:00.000Z",
        },
    )
    .await
    .expect("prune");

    assert_eq!(report.sessions, 1, "idle session removed, live one kept");
    assert_eq!(report.login_attempts, 1);
    assert_eq!(report.audit_log, 1);
    assert_eq!(report.revoked_tokens, 1);
    for (table, expected) in [
        ("sessions", 1),
        ("login_attempts", 1),
        ("audit_log", 1),
        ("api_tokens", 1),
    ] {
        let rows = db
            .query(&format!("SELECT count(*) AS n FROM {table}"), &[])
            .await
            .expect("count");
        assert_eq!(rows[0].get("n").and_then(|v| v.as_i64()), Some(expected), "{table}");
    }
}
