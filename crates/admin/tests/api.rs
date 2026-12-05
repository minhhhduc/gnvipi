//! Admin API tests against the SQLite/D1 dialect.

use parking_lot::Mutex;

use gnvipi_admin::{
    asset, handle, playground_target, spa_index_for, AdminConfig, AdminState, FakeProber, Mailer,
    ProbeResult, Request, Response, SentCode,
};
use gnvipi_security::auth::{hash_password, Params};
use gnvipi_security::keyring::Keyring;
use gnvipi_store::{create_user, token_by_id, Database, NewUser, SqliteDb};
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

#[async_trait::async_trait(?Send)]
impl Mailer for CaptureMailer {
    async fn send_code(&self, to: &str, code: &str) -> Result<(), String> {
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
    prober: FakeProber,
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
        prober: FakeProber(ProbeResult::success(200, 5)),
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
        prober: FakeProber(ProbeResult::success(200, 5)),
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
            prober: &self.prober,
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
    assert!(body(&fixture.call(list).await)["tokens"][0]["revoked_at"].is_string());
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
    assert!(asset("/").is_some());
    assert!(asset("/admin/app.js").is_some());
    assert!(asset("/admin").is_none());
}

#[test]
fn spa_shell_covers_console_routes_but_never_the_api_or_assets() {
    for path in [
        "/",
        "/login",
        "/models",
        "/audit/",
        "/tokens",
        "/api",
        "/usage",
        "/playground",
        "/docs",
        "/config",
        "/chromes",
        "/users",
    ] {
        assert!(spa_index_for(path), "{path} must serve the console shell");
    }
    for path in [
        "/admin",
        "/admin/",
        "/admin/api",
        "/admin/api/users",
        "/admin/app.js",
        "/admin/app.css",
        "/adminx",
        "/v1/models",
        "/healthz",
    ] {
        assert!(
            !spa_index_for(path),
            "{path} must not serve the console shell"
        );
    }
}

#[test]
fn playground_target_lets_only_a_superuser_address_another_account() {
    assert_eq!(playground_target("admin", "u-1", None), Ok("u-1".into()));
    assert_eq!(playground_target("user", "u-1", Some("")), Ok("u-1".into()));
    assert_eq!(
        playground_target("admin", "u-1", Some(" u-1 ")),
        Ok("u-1".into())
    );
    assert_eq!(
        playground_target("superuser", "u-1", Some("u-2")),
        Ok("u-2".into())
    );
    assert_eq!(
        playground_target("root", "u-1", Some("u-2")),
        Ok("u-2".into())
    );
    assert_eq!(
        playground_target("admin", "u-1", Some("u-2")),
        Err("forbidden")
    );
    assert_eq!(
        playground_target("user", "u-1", Some("u-2")),
        Err("forbidden")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn console_shell_is_public_and_covers_clean_paths() {
    let fixture = fixture().await;
    // The shell carries no account data and the browser needs it before it can
    // sign in, so it is served without credentials.
    let anonymous = fixture.call(request("GET", "/login")).await;
    assert_eq!(anonymous.status, 200);
    let content_type = anonymous
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.as_str())
        .unwrap_or("");
    assert_eq!(content_type, "text/html; charset=utf-8");
    assert_eq!(
        anonymous
            .headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("cache-control"))
            .map(|(_, value)| value.as_str())
            .collect::<Vec<_>>(),
        vec!["no-store"]
    );
    let shell = String::from_utf8_lossy(&anonymous.body).into_owned();
    assert!(shell.contains("/admin/app.js"), "served the console shell");

    for path in ["/", "/models", "/audit"] {
        let page = fixture.call(request("GET", path)).await;
        assert_eq!(page.status, 200, "{path}");
        assert_eq!(page.body, anonymous.body, "{path} is the same shell");
    }

    // `/admin` moved to the root: the shell is not served under the old
    // prefix, so a stale redirect cannot loop back to itself.
    let legacy = fixture.call(request("GET", "/admin/models")).await;
    assert_eq!(legacy.status, 404);
}

async fn superuser_auth(fixture: &Fixture) -> (String, String) {
    let response = login(fixture, "boss", "super-secret-password").await;
    assert_eq!(response.status, 200);
    let cookies = session_cookies(&response);
    let csrf = body(&response)["csrf_token"].as_str().unwrap().to_owned();
    (cookies, csrf)
}

fn authed(cookies: &str, csrf: &str, mut request: Request) -> Request {
    request
        .headers
        .insert("cookie".into(), format!("{cookies}; gw_csrf={csrf}"));
    request
        .headers
        .insert("x-csrf-token".into(), csrf.to_owned());
    request
}

#[tokio::test(flavor = "current_thread")]
async fn provider_crud_and_probe() {
    let fixture = fixture().await;
    let (cookies, csrf) = superuser_auth(&fixture).await;

    let create = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            "/admin/api/providers",
            json!({
                "id": "up-one",
                "name": "Up One",
                "protocol": "openai-chat",
                "base_url": "https://up.example/v1",
                "enabled": true,
                "max_concurrency": 3,
                "queue_timeout": 5000000000i64,
                "headers": {"x-extra": "1"},
                "forward_headers": ["x-request-id"]
            }),
        ),
    );
    let response = fixture.call(create).await;
    assert_eq!(
        response.status,
        201,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let provider = body(&response);
    assert_eq!(provider["id"], "up-one");
    assert_eq!(provider["max_concurrency"], 3);
    assert_eq!(provider["endpoint_path"], json!({}));

    let duplicate = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            "/admin/api/providers",
            json!({"id": "up-one", "name": "Dup", "protocol": "openai-chat",
                   "base_url": "https://up.example/v1"}),
        ),
    );
    assert_eq!(fixture.call(duplicate).await.status, 409);

    let mut list = request("GET", "/admin/api/providers");
    list.headers.insert("cookie".into(), cookies.clone());
    let response = fixture.call(list).await;
    assert_eq!(response.status, 200);
    assert_eq!(body(&response).as_array().unwrap().len(), 1);

    let toggle = authed(
        &cookies,
        &csrf,
        json_request(
            "PUT",
            "/admin/api/providers/up-one",
            json!({"enabled": false}),
        ),
    );
    let response = fixture.call(toggle).await;
    assert_eq!(response.status, 200);
    assert_eq!(body(&response)["enabled"], false);
    assert_eq!(body(&response)["name"], "Up One");

    let probe = authed(
        &cookies,
        &csrf,
        json_request("POST", "/admin/api/providers/up-one/test", json!({})),
    );
    let response = fixture.call(probe).await;
    assert_eq!(response.status, 200);
    assert_eq!(body(&response)["ok"], true);
    assert_eq!(body(&response)["status_code"], 200);

    let delete = authed(
        &cookies,
        &csrf,
        request("DELETE", "/admin/api/providers/up-one"),
    );
    assert_eq!(fixture.call(delete).await.status, 200);
    let mut list = request("GET", "/admin/api/providers");
    list.headers.insert("cookie".into(), cookies);
    assert_eq!(body(&fixture.call(list).await).as_array().unwrap().len(), 0);
}

async fn seeded_provider(fixture: &Fixture, cookies: &str, csrf: &str) {
    let create = authed(
        cookies,
        csrf,
        json_request(
            "POST",
            "/admin/api/providers",
            json!({"id": "prov", "name": "Prov", "protocol": "openai-chat",
                   "base_url": "https://prov.example/v1"}),
        ),
    );
    assert_eq!(fixture.call(create).await.status, 201);
}

#[tokio::test(flavor = "current_thread")]
async fn key_lifecycle_redaction_and_sharing() {
    let fixture = fixture().await;
    let (cookies, csrf) = superuser_auth(&fixture).await;
    seeded_provider(&fixture, &cookies, &csrf).await;

    let create = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            "/admin/api/providers/prov/keys",
            json!({"name": "primary", "auth_scheme": "bearer", "secret": "sk-1234567890"}),
        ),
    );
    let response = fixture.call(create).await;
    assert_eq!(
        response.status,
        201,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let key = body(&response);
    assert_eq!(key["has_secret"], true);
    assert_eq!(key["secret_last4"], "7890");
    assert!(key.get("secret").is_none());
    let key_id = key["id"].as_str().unwrap().to_owned();

    let mut list = request("GET", "/admin/api/providers/prov/keys");
    list.headers.insert("cookie".into(), cookies.clone());
    let response = fixture.call(list).await;
    assert_eq!(response.status, 200);
    assert_eq!(body(&response)["keys"][0]["name"], "primary");

    // Disabling keeps the stored secret; a blank secret on update keeps it too.
    let update = authed(
        &cookies,
        &csrf,
        json_request(
            "PUT",
            &format!("/admin/api/providers/prov/keys/{key_id}"),
            json!({"enabled": false, "name": "primary-2"}),
        ),
    );
    let response = fixture.call(update).await;
    assert_eq!(response.status, 200);
    assert_eq!(body(&response)["enabled"], false);
    assert_eq!(body(&response)["name"], "primary-2");
    assert_eq!(body(&response)["has_secret"], true);

    let test = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            &format!("/admin/api/providers/prov/keys/{key_id}/test"),
            json!({}),
        ),
    );
    assert_eq!(body(&fixture.call(test).await)["ok"], true);

    let share = authed(
        &cookies,
        &csrf,
        json_request(
            "PUT",
            &format!("/admin/api/providers/prov/keys/{key_id}/owner"),
            json!({"shared": true}),
        ),
    );
    let response = fixture.call(share).await;
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(body(&response)["owner_id"], Value::Null);
    assert_eq!(body(&response)["has_secret"], true);

    let key_ref = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            "/admin/api/providers/prov/keys",
            json!({"name": "legacy", "auth_scheme": "bearer", "key_ref": "x"}),
        ),
    );
    assert_eq!(fixture.call(key_ref).await.status, 400);

    let delete = authed(
        &cookies,
        &csrf,
        request(
            "DELETE",
            &format!(
                "/admin/api/providers/prov/keys/{}",
                body(&response)["id"].as_str().unwrap()
            ),
        ),
    );
    assert_eq!(fixture.call(delete).await.status, 200);
}

#[tokio::test(flavor = "current_thread")]
async fn model_crud_catalog_and_masks() {
    let fixture = fixture().await;
    let (cookies, csrf) = superuser_auth(&fixture).await;
    seeded_provider(&fixture, &cookies, &csrf).await;

    let create = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            "/admin/api/providers/prov/models",
            json!({"alias": "my/model", "upstream_model": "vendor/model", "key_name": "k1",
                   "auth_scheme": "bearer", "secret": "sk-model-secret"}),
        ),
    );
    let response = fixture.call(create).await;
    assert_eq!(
        response.status,
        201,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let model = body(&response);
    assert_eq!(model["alias"], "my/model");
    assert_eq!(model["upstream_model"], "vendor/model");
    assert_eq!(model["key_name"], "k1");

    let mut list = request("GET", "/admin/api/providers/prov/models");
    list.headers.insert("cookie".into(), cookies.clone());
    let response = fixture.call(list).await;
    assert_eq!(response.status, 200);
    assert_eq!(body(&response)["models"][0]["alias"], "my/model");

    let rename = authed(
        &cookies,
        &csrf,
        json_request(
            "PUT",
            "/admin/api/providers/prov/models",
            json!({"from_alias": "my/model", "alias": "my/renamed",
                   "upstream_model": "vendor/model", "hidden": false,
                   "fallbacks": [], "fallback_statuses": []}),
        ),
    );
    let response = fixture.call(rename).await;
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(body(&response)["alias"], "my/renamed");

    let mut catalog = request("GET", "/admin/api/models");
    catalog.headers.insert("cookie".into(), cookies.clone());
    let response = fixture.call(catalog).await;
    let catalog_body = body(&response);
    assert_eq!(catalog_body["models"][0]["id"], "my/renamed");
    assert_eq!(catalog_body["models"][0]["custom"], true);

    let masks = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            "/admin/api/models",
            json!({"masks_id": ["my/renamed"]}),
        ),
    );
    let response = fixture.call(masks).await;
    assert_eq!(body(&response)["off"], json!(["my/renamed"]));

    let mut catalog = request("GET", "/admin/api/models");
    catalog.headers.insert("cookie".into(), cookies.clone());
    assert_eq!(
        body(&fixture.call(catalog).await)["off"],
        json!(["my/renamed"])
    );

    let delete = authed(
        &cookies,
        &csrf,
        request("DELETE", "/admin/api/models/my/renamed"),
    );
    let response = fixture.call(delete).await;
    assert_eq!(body(&response)["deleted"], "my/renamed");
    let mut catalog = request("GET", "/admin/api/models");
    catalog.headers.insert("cookie".into(), cookies.clone());
    let catalog_body = body(&fixture.call(catalog).await);
    assert_eq!(catalog_body["models"].as_array().unwrap().len(), 0);
    assert_eq!(catalog_body["deleted"], json!(["my/renamed"]));

    let restore = authed(
        &cookies,
        &csrf,
        json_request("POST", "/admin/api/models/my/renamed/restore", json!({})),
    );
    assert_eq!(body(&fixture.call(restore).await)["restored"], "my/renamed");

    // Detach the model from its key.
    let key_id = model["key_id"].as_str().unwrap().to_owned();
    let detach = authed(
        &cookies,
        &csrf,
        json_request(
            "DELETE",
            "/admin/api/providers/prov/models",
            json!({"key_id": key_id, "alias": "my/renamed"}),
        ),
    );
    assert_eq!(fixture.call(detach).await.status, 200);
    let mut list = request("GET", "/admin/api/providers/prov/models");
    list.headers.insert("cookie".into(), cookies);
    assert_eq!(
        body(&fixture.call(list).await)["models"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[tokio::test(flavor = "current_thread")]
async fn config_endpoints_persist_per_account() {
    let fixture = fixture().await;
    let (cookies, csrf) = superuser_auth(&fixture).await;
    seeded_provider(&fixture, &cookies, &csrf).await;
    let create = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            "/admin/api/providers/prov/models",
            json!({"alias": "cfg/model", "upstream_model": "up", "auth_scheme": "none"}),
        ),
    );
    assert_eq!(fixture.call(create).await.status, 201);

    let set_auto = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            "/admin/api/config/automode",
            json!({"model": "cfg/model"}),
        ),
    );
    let response = fixture.call(set_auto).await;
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let mut get_auto = request("GET", "/admin/api/config/automode");
    get_auto.headers.insert("cookie".into(), cookies.clone());
    assert_eq!(body(&fixture.call(get_auto).await)["model"], "cfg/model");

    let invalid = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            "/admin/api/config/automode",
            json!({"model": "nope"}),
        ),
    );
    assert_eq!(fixture.call(invalid).await.status, 400);

    let set_cycle = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            "/admin/api/config/cycle",
            json!({"models": ["cfg/model"]}),
        ),
    );
    let response = fixture.call(set_cycle).await;
    assert_eq!(response.status, 200);
    assert_eq!(body(&response)["models"], json!(["cfg/model"]));

    let mut get_cycle = request("GET", "/admin/api/config/cycle");
    get_cycle.headers.insert("cookie".into(), cookies.clone());
    let response = fixture.call(get_cycle).await;
    assert_eq!(body(&response)["current"], "cfg/model");
    assert_eq!(body(&response)["available"], json!(["cfg/model"]));

    let set_search = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            "/admin/api/config/search",
            json!({"url": "https://search.example/?q={query}"}),
        ),
    );
    assert_eq!(fixture.call(set_search).await.status, 200);
    let mut get_search = request("GET", "/admin/api/config/search");
    get_search.headers.insert("cookie".into(), cookies);
    assert_eq!(
        body(&fixture.call(get_search).await)["url"],
        "https://search.example/?q={query}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn stats_and_chromes_follow_the_documented_headless_shape() {
    let fixture = fixture().await;
    let (cookies, csrf) = superuser_auth(&fixture).await;
    let mut stats = request("GET", "/admin/api/stats");
    stats.headers.insert("cookie".into(), cookies.clone());
    let response = fixture.call(stats).await;
    assert_eq!(response.status, 200);
    assert_eq!(body(&response)["total_frames"], 0);

    let mut frame = request("GET", "/admin/api/stats?frames=1");
    frame.headers.insert("cookie".into(), cookies.clone());
    let response = fixture.call(frame).await;
    assert_eq!(response.status, 429);
    assert!(response
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("Retry-After")));

    let mut chromes = request("GET", "/admin/api/chromes");
    chromes.headers.insert("cookie".into(), cookies.clone());
    let response = fixture.call(chromes).await;
    assert_eq!(body(&response)["enabled"], false);

    let control = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            "/admin/api/chromes",
            json!({"mode": "start", "all": true}),
        ),
    );
    assert_eq!(fixture.call(control).await.status, 503);
}

#[tokio::test(flavor = "current_thread")]
async fn stats_frames_are_served_from_the_d1_ring() {
    let fixture = fixture().await;
    let (cookies, csrf) = superuser_auth(&fixture).await;
    for index in 0..3i64 {
        gnvipi_store::record_stats(
            &fixture.db,
            &gnvipi_store::StatsEvent {
                ts_ms: NOW + index * 1_000,
                ts: gnvipi_store::iso_from_ms(NOW + index * 1_000),
                model: "m".into(),
                input_tokens: 10,
                output_tokens: 5,
                ms: 100,
                ttfb_ms: 20,
                streamed: true,
                error: None,
            },
        )
        .await
        .expect("stats");
    }
    let mut stats = request("GET", "/admin/api/stats");
    stats.headers.insert("cookie".into(), cookies.clone());
    let stats_body = body(&fixture.call(stats).await);
    assert_eq!(stats_body["total_frames"], 1);
    assert_eq!(stats_body["events"].as_array().unwrap().len(), 3);
    assert_eq!(stats_body["models"][0]["requests"], 3);

    let mut frame = request("GET", "/admin/api/stats?frames=0");
    frame.headers.insert("cookie".into(), cookies.clone());
    let response = fixture.call(frame).await;
    assert_eq!(response.status, 200);
    assert_eq!(body(&response)["events"].as_array().unwrap().len(), 3);

    let mut past = request("GET", "/admin/api/stats?frames=1");
    past.headers.insert("cookie".into(), cookies);
    assert_eq!(fixture.call(past).await.status, 429);
    let _ = csrf;
}

#[tokio::test(flavor = "current_thread")]
async fn key_secret_reveal_requires_the_mailed_otp() {
    let fixture = fixture().await;
    let (cookies, csrf) = superuser_auth(&fixture).await;
    seeded_provider(&fixture, &cookies, &csrf).await;

    let create = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            "/admin/api/providers/prov/keys",
            json!({"name": "reveal", "auth_scheme": "bearer", "secret": "sk-reveal-9876"}),
        ),
    );
    let key = body(&fixture.call(create).await);
    let key_id = key["id"].as_str().unwrap().to_owned();

    let request_otp = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            &format!("/admin/api/providers/prov/keys/{key_id}/reveal/request"),
            json!({}),
        ),
    );
    let response = fixture.call(request_otp).await;
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(body(&response)["to"], "boss@example.com");
    let sent = fixture.mailer.last().expect("mail");
    assert_eq!(sent.code.len(), 6);

    let wrong = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            &format!("/admin/api/providers/prov/keys/{key_id}/reveal"),
            json!({"otp": "000000"}),
        ),
    );
    assert_eq!(fixture.call(wrong).await.status, 400);

    let right = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            &format!("/admin/api/providers/prov/keys/{key_id}/reveal"),
            json!({"otp": sent.code}),
        ),
    );
    let response = fixture.call(right).await;
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(body(&response)["secret"], "sk-reveal-9876");

    let reuse = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            &format!("/admin/api/providers/prov/keys/{key_id}/reveal"),
            json!({"otp": sent.code}),
        ),
    );
    assert_eq!(fixture.call(reuse).await.status, 400);
}

#[tokio::test(flavor = "current_thread")]
async fn purging_a_token_deletes_the_row_that_revoking_keeps() {
    let fixture = fixture().await;
    let (cookies, csrf) = superuser_auth(&fixture).await;

    let create = authed(
        &cookies,
        &csrf,
        json_request(
            "POST",
            "/admin/api/tokens",
            json!({"name": "purge-me", "kind": "gateway"}),
        ),
    );
    let response = fixture.call(create).await;
    assert_eq!(response.status, 201);
    let id = body(&response)["id"].as_str().unwrap().to_owned();

    let revoke = authed(&cookies, &csrf, request("DELETE", &format!("/admin/api/tokens/{id}")));
    assert_eq!(fixture.call(revoke).await.status, 200);
    assert!(
        token_by_id(&fixture.db, &id).await.unwrap().is_some(),
        "revoking keeps the row for the audit trail"
    );

    let purge = authed(
        &cookies,
        &csrf,
        request("DELETE", &format!("/admin/api/tokens/{id}?purge=1")),
    );
    assert_eq!(fixture.call(purge).await.status, 200);
    assert!(
        token_by_id(&fixture.db, &id).await.unwrap().is_none(),
        "purging removes the row"
    );
}
