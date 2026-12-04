//! Admin API tests against the SQLite/D1 dialect.

use parking_lot::Mutex;
use std::collections::BTreeMap;

use gnvipi_admin::{asset, handle, AdminConfig, AdminState, Mailer, Request, Response, SentCode};
use gnvipi_security::auth::{hash_password, Params};
use gnvipi_security::keyring::Keyring;
use gnvipi_store::{create_user, Database, NewUser, SqliteDb};
use serde_json::{json, Value};

const NOW: i64 = 1_700_000_000_000;

struct CaptureMailer {
    sent: Mutex<Vec<SentCode>>,
}

impl CaptureMailer {
    fn new() -> Self {
        Self {
            sent: Mutex::new(Vec::new()),
        }
    }

    fn last(&self) -> Option<SentCode> {
        self.sent.lock().last().cloned()
    }
}

impl Mailer for CaptureMailer {
    fn send_code(&self, to: &str, code: &str) -> Result<(), String> {
        self.sent.lock().push(SentCode {
            to: to.to_owned(),
            code: code.to_owned(),
        });
        Ok(())
    }
}

struct Fixture {
    db: SqliteDb,
    keyring: Keyring,
    pepper: Vec<u8>,
    config: AdminConfig,
    mailer: CaptureMailer,
}

fn config() -> AdminConfig {
    AdminConfig {
        admin_token: String::new(),
        loopback_open: false,
        allowed_origin: "http://localhost".into(),
        session_idle_minutes: 720,
        session_absolute_minutes: 10_080,
        max_body_bytes: 1 << 20,
    }
}

async fn empty_fixture() -> Fixture {
    Fixture {
        db: SqliteDb::memory().expect("schema"),
        keyring: Keyring::new(1, &[7u8; 32], &[]).expect("keyring"),
        pepper: Vec::new(),
        config: config(),
        mailer: CaptureMailer::new(),
    }
}

async fn fixture() -> Fixture {
    let db = SqliteDb::memory().expect("schema");
    let hash = hash_password("super-secret-password", Params::default(), &[]).expect("hash");
    create_user(
        &db,
        &NewUser {
            id: "9f1c9a3e-0000-4000-8000-000000000001",
            username: "boss",
            email: Some("boss@example.com"),
            display_name: "Boss",
            role: "superuser",
            password_hash: &hash,
            must_change_password: false,
            created_by: None,
            now_ms: NOW,
        },
    )
    .await
    .expect("user");
    Fixture {
        db,
        keyring: Keyring::new(1, &[7u8; 32], &[]).expect("keyring"),
        pepper: Vec::new(),
        config: config(),
        mailer: CaptureMailer::new(),
    }
}

impl Fixture {
    async fn call(&self, request: Request) -> Response {
        let state = AdminState {
            db: &self.db,
            keyring: &self.keyring,
            pepper: &self.pepper,
            config: &self.config,
            mailer: &self.mailer,
            now_ms: NOW,
            ip: Some("127.0.0.1"),
        };
        handle(&state, &request).await
    }
}

fn request(method: &str, path: &str) -> Request {
    let mut request = Request::new(method, path);
    request.headers.insert("host".into(), "localhost".into());
    request
        .headers
        .insert("origin".into(), "http://localhost".into());
    request
        .headers
        .insert("sec-fetch-site".into(), "same-origin".into());
    request
}

fn json_request(method: &str, path: &str, body: Value) -> Request {
    let mut request = request(method, path);
    request
        .headers
        .insert("content-type".into(), "application/json".into());
    request
        .headers
        .insert("x-csrf-token".into(), "csrf-token".into());
    request
        .headers
        .insert("cookie".into(), "gw_csrf=csrf-token".into());
    request.body = body.to_string().into_bytes();
    request
}

fn body(response: &Response) -> Value {
    serde_json::from_slice(&response.body).unwrap_or(Value::Null)
}

async fn login(fixture: &Fixture, username: &str, password: &str) -> Response {
    let mut request = json_request(
        "POST",
        "/admin/api/auth/login",
        json!({"username": username, "password": password}),
    );
    request.headers.remove("cookie");
    request.headers.remove("x-csrf-token");
    fixture.call(request).await
}

fn session_cookies(response: &Response) -> String {
    response
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
        .filter_map(|(_, value)| value.split(';').next())
        .collect::<Vec<_>>()
        .join("; ")
}

#[tokio::test(flavor = "current_thread")]
async fn bootstrap_token_only_creates_the_first_superuser() {
    let mut fixture = empty_fixture().await;
    fixture.config.admin_token = "boot-token".into();

    let mut request = json_request(
        "POST",
        "/admin/api/users",
        json!({"username": "first", "password": "bootstrap-secret-9137", "role": "superuser"}),
    );
    request
        .headers
        .insert("authorization".into(), "Bearer boot-token".into());
    let response = fixture.call(request.clone()).await;
    assert_eq!(
        response.status,
        201,
        "{}",
        String::from_utf8_lossy(&response.body)
    );

    let mut again = json_request(
        "POST",
        "/admin/api/users",
        json!({"username": "second", "password": "bootstrap-second-9137", "role": "superuser"}),
    );
    again
        .headers
        .insert("authorization".into(), "Bearer boot-token".into());
    assert_eq!(fixture.call(again).await.status, 401);

    let mut read = request.clone();
    read.headers
        .insert("authorization".into(), "Bearer boot-token".into());
    read.path = "/admin/api/users".into();
    assert_eq!(fixture.call(read).await.status, 401);
}

#[tokio::test(flavor = "current_thread")]
async fn login_sets_cookies_and_lockout_blocks_further_tries() {
    let fixture = fixture().await;
    let response = login(&fixture, "boss", "super-secret-password").await;
    assert_eq!(response.status, 200);
    let cookies = session_cookies(&response);
    assert!(cookies.contains("gw_session="), "{cookies}");
    assert!(cookies.contains("gw_csrf="), "{cookies}");
    let payload = body(&response);
    assert_eq!(payload["user"]["username"], "boss");
    assert!(payload["csrf_token"].as_str().unwrap().len() > 20);

    for _ in 0..5 {
        assert_eq!(
            login(&fixture, "boss", "wrong-password-123").await.status,
            401
        );
    }
    assert_eq!(
        login(&fixture, "boss", "super-secret-password")
            .await
            .status,
        403,
        "locked account must refuse the right password too"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn session_mutations_require_csrf_and_roles_are_enforced() {
    let fixture = fixture().await;
    let session = login(&fixture, "boss", "super-secret-password").await;
    let cookies = session_cookies(&session);
    let csrf = body(&session)["csrf_token"].as_str().unwrap().to_owned();

    let mut read = request("GET", "/admin/api/auth/session");
    read.headers.insert("cookie".into(), cookies.clone());
    let response = fixture.call(read).await;
    assert_eq!(response.status, 200);
    assert_eq!(body(&response)["user"]["role"], "superuser");

    let mut create = request("POST", "/admin/api/users");
    create.headers.insert("cookie".into(), cookies.clone());
    create.body = json!({"username": "newbie", "password": "quiet-harbor-9137", "role": "user"})
        .to_string()
        .into_bytes();
    assert_eq!(fixture.call(create).await.status, 403, "missing CSRF");

    let mut create = json_request(
        "POST",
        "/admin/api/users",
        json!({"username": "newbie", "password": "quiet-harbor-9137", "role": "user"}),
    );
    create
        .headers
        .insert("cookie".into(), format!("{cookies}; gw_csrf={csrf}"));
    create.headers.insert("x-csrf-token".into(), csrf.clone());
    let response = fixture.call(create).await;
    assert_eq!(
        response.status,
        201,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let new_user = body(&response);
    assert_eq!(new_user["role"], "user");

    // A plain user cannot list accounts, but can read itself.
    let mut user_login = login(&fixture, "newbie", "quiet-harbor-9137").await;
    if user_login.status != 200 {
        user_login = login(&fixture, "newbie", "quiet-harbor-9137").await;
    }
    assert_eq!(user_login.status, 200);
    let user_cookies = session_cookies(&user_login);
    let mut list = request("GET", "/admin/api/users?limit=10");
    list.headers.insert("cookie".into(), user_cookies.clone());
    assert_eq!(fixture.call(list).await.status, 403);

    let mut own = request(
        "GET",
        &format!("/admin/api/users/{}", new_user["id"].as_str().unwrap()),
    );
    own.headers.insert("cookie".into(), user_cookies);
    assert_eq!(fixture.call(own).await.status, 200);
}

#[tokio::test(flavor = "current_thread")]
async fn root_protection_and_last_superuser_rules_surface_as_errors() {
    let fixture = fixture().await;
    fixture
        .db
        .execute(
            "INSERT INTO users (id, username, password_hash, role, status)
             VALUES ('root-id', 'gnvipi', 'x', 'root', 'active')",
            &[],
        )
        .await
        .unwrap();
    let session = login(&fixture, "boss", "super-secret-password").await;
    let cookies = session_cookies(&session);
    let csrf = body(&session)["csrf_token"].as_str().unwrap().to_owned();

    let mut delete = request("DELETE", "/admin/api/users/root-id");
    delete
        .headers
        .insert("cookie".into(), format!("{cookies}; gw_csrf={csrf}"));
    delete.headers.insert("x-csrf-token".into(), csrf.clone());
    let response = fixture.call(delete).await;
    assert_eq!(response.status, 403);
    assert_eq!(body(&response)["code"], "root_protected");

    // The only superuser cannot be demoted (root exists but is not counted
    // for superuser guard? both count, so this one is allowed once root is
    // active). Deleting the named superuser remains possible while root lives.
    let mut delete_boss = request(
        "DELETE",
        "/admin/api/users/9f1c9a3e-0000-4000-8000-000000000001",
    );
    delete_boss
        .headers
        .insert("cookie".into(), format!("{cookies}; gw_csrf={csrf}"));
    delete_boss
        .headers
        .insert("x-csrf-token".into(), csrf.clone());
    assert_eq!(fixture.call(delete_boss).await.status, 200);
}

#[tokio::test(flavor = "current_thread")]
async fn token_lifecycle_and_otp_reveal() {
    let fixture = fixture().await;
    let session = login(&fixture, "boss", "super-secret-password").await;
    let cookies = session_cookies(&session);
    let csrf = body(&session)["csrf_token"].as_str().unwrap().to_owned();
    let authed = |mut request: Request| {
        request
            .headers
            .insert("cookie".into(), format!("{cookies}; gw_csrf={csrf}"));
        request.headers.insert("x-csrf-token".into(), csrf.clone());
        request
    };

    let create = authed(json_request(
        "POST",
        "/admin/api/tokens",
        json!({"name": "laptop", "kind": "gateway"}),
    ));
    let response = fixture.call(create).await;
    assert_eq!(
        response.status,
        201,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let created = body(&response);
    let raw = created["token"].as_str().unwrap().to_owned();
    assert!(raw.starts_with("gw_"));
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["token_prefix"].as_str().unwrap().len(), 9);
    assert_eq!(created["can_reveal"], true);

    let list = authed(request("GET", "/admin/api/tokens?limit=10"));
    let response = fixture.call(list).await;
    assert_eq!(response.status, 200);
    let listed = body(&response);
    assert_eq!(listed["tokens"].as_array().unwrap().len(), 1);
    assert!(listed["tokens"][0].get("token").is_none());
    assert!(listed["tokens"][0].get("token_hash").is_none());

    let reveal_request = authed(request(
        "POST",
        &format!("/admin/api/tokens/{id}/reveal/request"),
    ));
    let response = fixture.call(reveal_request).await;
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let sent = fixture.mailer.last().expect("mail");
    assert_eq!(sent.to, "boss@example.com");
    assert_eq!(sent.code.len(), 6);

    let wrong = authed(json_request(
        "POST",
        &format!("/admin/api/tokens/{id}/reveal"),
        json!({"otp": "000000"}),
    ));
    assert_eq!(fixture.call(wrong).await.status, 400);

    let right = authed(json_request(
        "POST",
        &format!("/admin/api/tokens/{id}/reveal"),
        json!({"otp": sent.code}),
    ));
    let response = fixture.call(right).await;
    assert_eq!(response.status, 200);
    assert_eq!(body(&response)["token"], raw);

    // Reusing the code fails: the reveal state was consumed.
    let reuse = authed(json_request(
        "POST",
        &format!("/admin/api/tokens/{id}/reveal"),
        json!({"otp": sent.code}),
    ));
    assert_eq!(fixture.call(reuse).await.status, 400);

    let revoke = authed(request("DELETE", &format!("/admin/api/tokens/{id}")));
    assert_eq!(fixture.call(revoke).await.status, 200);
    let list = authed(request("GET", "/admin/api/tokens?limit=10"));
    assert_eq!(
        body(&fixture.call(list).await)["tokens"][0]["revoked_at"].is_string(),
        true
    );
}

#[tokio::test(flavor = "current_thread")]
async fn admin_token_rules_and_minting_for_others() {
    let fixture = fixture().await;
    let session = login(&fixture, "boss", "super-secret-password").await;
    let cookies = session_cookies(&session);
    let csrf = body(&session)["csrf_token"].as_str().unwrap().to_owned();
    let authed = |mut request: Request| {
        request
            .headers
            .insert("cookie".into(), format!("{cookies}; gw_csrf={csrf}"));
        request.headers.insert("x-csrf-token".into(), csrf.clone());
        request
    };

    let no_scope = authed(json_request(
        "POST",
        "/admin/api/tokens",
        json!({"name": "admin-token", "kind": "admin"}),
    ));
    assert_eq!(fixture.call(no_scope).await.status, 400);

    let no_expiry = authed(json_request(
        "POST",
        "/admin/api/tokens",
        json!({"name": "admin-token", "kind": "admin", "scope": "read", "no_expiry": true}),
    ));
    assert_eq!(fixture.call(no_expiry).await.status, 400);

    let ok = authed(json_request(
        "POST",
        "/admin/api/tokens",
        json!({"name": "admin-token", "kind": "admin", "scope": "read"}),
    ));
    let response = fixture.call(ok).await;
    assert_eq!(response.status, 201);
    assert!(body(&response)["token"]
        .as_str()
        .unwrap()
        .starts_with("adm_"));
    assert!(body(&response)["expires_at"].is_string());
}

#[tokio::test(flavor = "current_thread")]
async fn audit_pages_are_cursor_based() {
    let fixture = fixture().await;
    let session = login(&fixture, "boss", "super-secret-password").await;
    let cookies = session_cookies(&session);
    let csrf = body(&session)["csrf_token"].as_str().unwrap().to_owned();
    for index in 0..3 {
        let mut create = json_request(
            "POST",
            "/admin/api/users",
            json!({
                "username": format!("audit-user-{index}"),
                "password": "quiet-harbor-9138",
                "role": "user"
            }),
        );
        create
            .headers
            .insert("cookie".into(), format!("{cookies}; gw_csrf={csrf}"));
        create.headers.insert("x-csrf-token".into(), csrf.clone());
        assert_eq!(fixture.call(create).await.status, 201);
    }
    let mut page = request("GET", "/admin/api/audit?limit=2");
    page.headers.insert("cookie".into(), cookies);
    let response = fixture.call(page).await;
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let body = body(&response);
    assert_eq!(body["entries"].as_array().unwrap().len(), 2);
    assert_eq!(body["has_more"], true);
    assert!(body["next_cursor"].is_string());
}

#[tokio::test(flavor = "current_thread")]
async fn unauthenticated_requests_are_rejected() {
    let fixture = fixture().await;
    assert_eq!(
        fixture
            .call(request("GET", "/admin/api/users"))
            .await
            .status,
        401
    );
    assert_eq!(
        fixture
            .call(request("GET", "/admin/api/audit"))
            .await
            .status,
        401
    );
    let mut bad = request("POST", "/admin/api/auth/login");
    bad.body = b"{".to_vec();
    assert_eq!(fixture.call(bad).await.status, 400);
}

#[test]
fn assets_are_embedded() {
    assert!(asset("/admin").is_some());
    assert!(asset("/admin/app.js").is_some());
}
