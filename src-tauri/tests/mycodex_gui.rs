//! Actual GUI RPC contracts using isolated stores and synthetic credentials only.
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::process::{Child, Command, Stdio};

struct Gui {
    root: tempfile::TempDir,
    child: Option<Child>,
    offline: bool,
}
impl Gui {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for dir in ["store", "codex", "home"] {
            std::fs::create_dir(root.path().join(dir)).unwrap();
        }
        Self {
            root,
            child: None,
            offline: false,
        }
    }
    fn command(&self, mode: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mycodex-auth-host"));
        command
            .arg(mode)
            .arg("--data-dir")
            .arg(self.root.path().join("store"))
            .arg("--codex-home")
            .arg(self.root.path().join("codex"))
            .env("CC_SWITCH_TEST_HOME", self.root.path().join("home"))
            .env("HOME", self.root.path().join("home"))
            .env("USERPROFILE", self.root.path().join("home"))
            .env("LOCALAPPDATA", self.root.path().join("home"))
            .env("MYCODEX_SYNTHETIC_CAPTURE_KEY", "synthetic-secret-env")
            // Usage tests serve a local endpoint; a machine proxy must not intercept it.
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env_remove("MYCODEX_SYNTHETIC_MISSING_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if self.offline {
            for name in [
                "HTTPS_PROXY",
                "HTTP_PROXY",
                "ALL_PROXY",
                "https_proxy",
                "http_proxy",
                "all_proxy",
            ] {
                command.env(name, "http://127.0.0.1:0");
            }
        }
        command
    }
    fn start(&mut self) {
        let mut child = self.command("serve").spawn().unwrap();
        let output = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            std::io::BufReader::new(output)
                .read_line(&mut line)
                .unwrap();
            let _ = tx.send(line);
        });
        self.child = Some(child);
        let ready = rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        assert!(!ready.is_empty(), "backend exited before ready");
        assert_eq!(
            serde_json::from_str::<Value>(&ready).unwrap()["protocolVersion"],
            3
        );
    }
    fn call(&self, method: &str, params: Value) -> Value {
        let mut child = self.command("rpc").spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(
                json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let response: Value = serde_json::from_slice(&output.stdout).unwrap();
        // Explicit raw editors can display credentials; errors and ordinary RPCs cannot.
        if !matches!(
            method,
            "gui/config/provider/preview" | "gui/config/provider/view"
        ) || response.get("error").is_some()
        {
            assert!(!String::from_utf8_lossy(&output.stdout).contains("synthetic-secret"));
        }
        assert!(!String::from_utf8_lossy(&output.stderr).contains("synthetic-secret"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("mcp-private-marker"));
        serde_json::from_slice(&output.stdout).unwrap()
    }
    fn ok(&self, method: &str, params: Value) -> Value {
        let response = self.call(method, params);
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }
    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    fn config(&self) -> String {
        std::fs::read_to_string(self.root.path().join("codex/config.toml")).unwrap()
    }
}
impl Drop for Gui {
    fn drop(&mut self) {
        self.stop();
    }
}

fn save(id: &str) -> Value {
    json!({"id":id,"name":id,"kind":"responses","baseUrl":"https://example.invalid/v1","apiKey":"synthetic-secret-key",
        "model":"model-a","presetId":"custom","commonConfigEnabled":true,
        "models":[{"model":"model-a","displayName":"Model A","contextWindow":32000,"reasoningLevels":["low","high"],"defaultReasoningLevel":"low","extension":true}],
        "advanced":{"requestHeaders":{"x-special":"synthetic-secret-header"},"queryParams":{"x-key":"synthetic-secret-query"}}})
}

#[test]
fn runtime_prepare_cleans_existing_fields_without_switching_accounts_or_losing_tools() {
    for routed in [false, true] {
        let mut gui = Gui::new();
        external_api(&gui, "synthetic-secret-before", "model-a");
        gui.start();
        let mut provider = save("prepare");
        if routed {
            provider["kind"] = json!("chat_completions");
        }
        gui.ok("gui/provider/save", provider);
        switch_gui(&gui, "prepare", "prepare-apply");
        gui.stop();
        gui.start();
        let auth = std::fs::read(gui.root.path().join("codex/auth.json")).ok();
        let original = format!("disable_response_storage=true\n{}\n[mcp_servers.legacy]\ntype='stdio'\ncommand='synthetic-tool'\nargs=['--keep']\nenv={{type='keep',KEY='synthetic-secret'}}\n", gui.config());
        std::fs::write(gui.root.path().join("codex/config.toml"), &original).unwrap();
        let before = gui.ok("gui/provider/list", json!({}));
        assert!(gui.ok("status", json!({}))["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("runtimeConfigPreparation")));
        assert_eq!(gui.ok("runtime/prepare", json!({}))["changed"], true);
        let cleaned = gui.config();
        let mut expected: toml::Value = original.parse().unwrap();
        expected
            .as_table_mut()
            .unwrap()
            .remove("disable_response_storage");
        expected["mcp_servers"]["legacy"]
            .as_table_mut()
            .unwrap()
            .remove("type");
        assert_eq!(cleaned.parse::<toml::Value>().unwrap(), expected);
        assert_eq!(
            std::fs::read(gui.root.path().join("codex/auth.json")).ok(),
            auth
        );
        let after = gui.ok("gui/provider/list", json!({}));
        assert_eq!(after["currentProviderId"], before["currentProviderId"]);
        assert_eq!(
            after["providers"].as_array().unwrap().len(),
            before["providers"].as_array().unwrap().len()
        );
        assert_eq!(after["route"], before["route"]);
        assert_eq!(gui.ok("runtime/prepare", json!({}))["changed"], false);
        assert_eq!(gui.config(), cleaned);
        let backups: Vec<_> = std::fs::read_dir(gui.root.path().join("store"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("config-before-compat-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), original);
        // A different client can reintroduce old fields while the host stays resident.
        std::fs::write(gui.root.path().join("codex/config.toml"), &original).unwrap();
        assert_eq!(gui.ok("runtime/prepare", json!({}))["changed"], true);
        assert_eq!(gui.config(), cleaned);
    }
}

#[test]
fn runtime_prepare_leaves_missing_or_invalid_config_untouched() {
    let mut gui = Gui::new();
    gui.start();
    assert_eq!(gui.ok("runtime/prepare", json!({}))["changed"], false);
    assert!(!gui.root.path().join("codex/config.toml").exists());
    std::fs::write(gui.root.path().join("codex/config.toml"), "invalid=[").unwrap();
    assert_eq!(
        gui.call("runtime/prepare", json!({}))["error"]["message"],
        "invalid_live_config"
    );
    assert_eq!(gui.config(), "invalid=[");
}

#[test]
fn browser_login_is_restorable_idempotent_and_cancellable_without_changing_live_auth() {
    let mut gui = Gui::new();
    gui.start();
    let snapshot = gui.ok("gui/account/list", json!({}));
    assert_eq!(snapshot["browserLoginAvailable"], cfg!(windows));
    let params = json!({"loginId":"browser-test","method":"browser"});
    if !cfg!(windows) {
        assert_eq!(
            gui.call("gui/account/login/start", params)["error"]["message"],
            "unsupported_target"
        );
        return;
    }
    let started = gui.ok("gui/account/login/start", params.clone());
    assert_eq!(started["status"], "pending");
    assert_eq!(started["method"], "browser");
    assert_eq!(started["userCode"], "");
    assert!(started["verificationUri"]
        .as_str()
        .unwrap()
        .starts_with("https://auth.openai.com/oauth/authorize?"));
    assert_eq!(gui.ok("gui/account/login/start", params), started);
    assert_eq!(
        gui.ok("gui/account/list", json!({}))["activeLogin"],
        started
    );
    assert_eq!(
        gui.call(
            "gui/account/login/start",
            json!({"loginId":"browser-test","method":"device"})
        )["error"]["message"],
        "login_id_conflict"
    );
    let cancelled = gui.ok(
        "gui/account/login/cancel",
        json!({"loginId":"browser-test"}),
    );
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["verificationUri"], "");
    assert_eq!(
        gui.ok("gui/account/login/get", json!({"loginId":"browser-test"})),
        cancelled
    );
    let snapshot = gui.ok("gui/account/list", json!({}));
    assert!(snapshot["activeLogin"].is_null());
    assert!(snapshot["accounts"].as_array().unwrap().is_empty());
    assert!(!gui.root.path().join("codex/auth.json").exists());
}

#[test]
fn context_settings_survive_save_restart_and_disable_with_or_without_conversion() {
    for kind in ["responses", "chat_completions", "anthropic"] {
        let mut gui = Gui::new();
        gui.start();
        assert!(gui.ok("status", json!({}))["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("contextSettings")));
        let mut params = save("context-settings");
        params["kind"] = json!(kind);
        params["commonConfigEnabled"] = json!(false);
        params["models"] = json!([]);
        params["advanced"] = json!({"modelContextWindow":1000000,
            "autoCompactTokenLimit":850000,"remoteCompaction":true});
        gui.ok("gui/provider/save", params.clone());
        let live: toml::Value = toml::from_str(&gui.config()).unwrap();
        assert_eq!(live["model_context_window"].as_integer(), Some(1000000));
        assert_eq!(
            live["model_auto_compact_token_limit"].as_integer(),
            Some(850000)
        );
        gui.stop();
        gui.start();
        let current = gui.ok("gui/provider/get", json!({"providerId":"context-settings"}));
        assert_eq!(current["advanced"]["autoCompactTokenLimit"], 850000);
        assert_eq!(current["advanced"]["remoteCompaction"], true);
        params["expectedVersion"] = current["version"].clone();
        params["name"] = json!("Renamed");
        params["advanced"] = json!({});
        let renamed = gui.ok("gui/provider/save", params.clone());
        assert_eq!(renamed["advanced"]["modelContextWindow"], 1000000);
        assert_eq!(renamed["advanced"]["remoteCompaction"], true);
        params["expectedVersion"] = renamed["version"].clone();
        params["advanced"] = json!({"modelContextWindow":null,
            "autoCompactTokenLimit":null,"remoteCompaction":false});
        let disabled = gui.ok("gui/provider/save", params);
        assert!(disabled["advanced"].get("modelContextWindow").is_none());
        assert!(disabled["advanced"].get("autoCompactTokenLimit").is_none());
        assert_eq!(disabled["advanced"]["remoteCompaction"], false);
        let live: toml::Value = toml::from_str(&gui.config()).unwrap();
        assert!(live.get("model_context_window").is_none());
        assert!(live.get("model_auto_compact_token_limit").is_none());
    }
}

fn switch_gui(gui: &Gui, id: &str, operation: &str) {
    let selected = gui.ok("gui/provider/get", json!({"providerId":id}));
    let preflight = gui.ok(
        "gui/provider/preflight",
        json!({"providerId":id,"expectedVersion":selected["version"]}),
    );
    gui.ok(
        "gui/provider/apply",
        json!({"providerId":id,"operationId":operation,
        "expectedVersion":selected["version"],"expectedFingerprint":preflight["fingerprint"]}),
    );
}

fn external_api(gui: &Gui, key: &str, model: &str) -> (Vec<u8>, Vec<u8>) {
    let config = format!("model='{model}'\nmodel_provider='external'\nmodel_reasoning_summary='detailed'\n[model_providers.external]\nbase_url='https://external.invalid/v1'\nwire_api='responses'\nrequires_openai_auth=true\n[mcp_servers.probe]\nurl='https://mcp.invalid'\nenabled=false\n");
    let auth = json!({"auth_mode":"apikey","OPENAI_API_KEY":key}).to_string();
    std::fs::write(gui.root.path().join("codex/config.toml"), &config).unwrap();
    std::fs::write(gui.root.path().join("codex/auth.json"), &auth).unwrap();
    (config.into_bytes(), auth.into_bytes())
}

fn assert_live_unchanged(gui: &Gui, before: &(Vec<u8>, Vec<u8>)) {
    assert_eq!(
        std::fs::read(gui.root.path().join("codex/config.toml")).unwrap(),
        before.0
    );
    assert_eq!(
        std::fs::read(gui.root.path().join("codex/auth.json")).unwrap(),
        before.1
    );
}

#[test]
fn auto_capture_api_reuses_identity_and_preserves_external_switch_and_tools() {
    let mut gui = Gui::new();
    let initial = external_api(&gui, "synthetic-secret-a", "model-a");
    gui.start();
    let first = gui.ok("gui/provider/list", json!({}));
    let a = first["currentProviderId"].as_str().unwrap().to_string();
    assert_eq!(first["providers"].as_array().unwrap().len(), 1);
    assert_eq!(first["liveState"], "current");
    assert_live_unchanged(&gui, &initial);
    assert_eq!(
        gui.ok("gui/mcp/list", json!({}))["servers"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let changed = external_api(&gui, "synthetic-secret-a", "model-edited");
    let edited = gui.ok("gui/provider/list", json!({}));
    assert_eq!(edited["currentProviderId"], a);
    assert_eq!(edited["providers"][0]["model"], "model-edited");
    let b_live = external_api(&gui, "synthetic-secret-b", "model-b");
    let second = gui.ok("gui/provider/list", json!({}));
    let b = second["currentProviderId"].as_str().unwrap().to_string();
    assert_ne!(a, b);
    assert_eq!(second["providers"].as_array().unwrap().len(), 2);
    let saved_a = gui.ok("gui/provider/get", json!({"providerId":a}));
    assert_eq!(
        saved_a["model"], "model-a",
        "external B must not be backfilled into A"
    );
    assert_live_unchanged(&gui, &b_live);
    gui.stop();
    gui.start();
    assert_eq!(
        gui.ok("gui/provider/list", json!({}))["currentProviderId"],
        b
    );
    assert_live_unchanged(&gui, &b_live);
    external_api(&gui, "synthetic-secret-a", "model-edited");
    let returned = gui.ok("gui/provider/list", json!({}));
    assert_eq!(returned["currentProviderId"], a);
    assert_eq!(returned["providers"].as_array().unwrap().len(), 2);
    assert_live_unchanged(&gui, &changed);
}

fn external_account(gui: &Gui, subject: &str, workspace: &str, model: &str) -> (Vec<u8>, Vec<u8>) {
    use base64::Engine;
    let claims = json!({"sub":subject,"email":format!("{subject}@example.invalid"),
        "https://api.openai.com/auth":{"chatgpt_account_id":workspace},"exp":4102444800_i64});
    let token = format!(
        "{}.{}.signature",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#),
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let auth = json!({"tokens":{"account_id":workspace,"id_token":token,"access_token":token,
        "refresh_token":format!("synthetic-secret-{subject}")},"last_refresh":"2024-01-01T00:00:00Z"}).to_string();
    let config = format!("model='{model}'\nmodel_reasoning_summary='detailed'\n");
    std::fs::write(gui.root.path().join("codex/config.toml"), &config).unwrap();
    std::fs::write(gui.root.path().join("codex/auth.json"), &auth).unwrap();
    (config.into_bytes(), auth.into_bytes())
}

#[test]
fn auto_capture_accounts_bind_uuid_and_never_replace_previous_identity() {
    let mut gui = Gui::new();
    let a_live = external_account(&gui, "alice", "team", "model-a");
    gui.start();
    let a = gui.ok("gui/provider/list", json!({}));
    assert_eq!(a["providers"][0]["kind"], "chatgpt", "{a}");
    assert_eq!(a["providers"][0]["accountLabel"], "alice@example.invalid");
    assert_live_unchanged(&gui, &a_live);
    let b_live = external_account(&gui, "bob", "team", "model-b");
    let b = gui.ok("gui/provider/list", json!({}));
    assert_eq!(b["providers"].as_array().unwrap().len(), 2);
    assert_ne!(a["currentProviderId"], b["currentProviderId"]);
    assert_eq!(
        gui.ok("gui/account/list", json!({}))["accounts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_live_unchanged(&gui, &b_live);
    external_account(&gui, "alice", "team", "model-a");
    let returned = gui.ok("gui/provider/list", json!({}));
    assert_eq!(returned["currentProviderId"], a["currentProviderId"]);
    assert_eq!(returned["providers"].as_array().unwrap().len(), 2);
    gui.stop();
    gui.start();
    assert_eq!(
        gui.ok("gui/provider/list", json!({}))["providers"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_live_unchanged(&gui, &a_live);
}

#[test]
fn auto_capture_preserves_native_oauth_metadata_across_account_switches() {
    let mut gui = Gui::new();
    let auth_path = gui.root.path().join("codex/auth.json");
    let mut captured = Vec::new();
    gui.start();
    for subject in ["alice", "bob"] {
        external_account(&gui, subject, "workspace", "model-a");
        let mut auth: Value = serde_json::from_slice(&std::fs::read(&auth_path).unwrap()).unwrap();
        auth["auth_mode"] = json!("chatgpt");
        auth["tokens"]["oauth_provenance"] = json!({
            "issuer": "https://auth.openai.com", "client_id": "app_EMoamEEZ73f0CkXaXp7hrann"
        });
        auth["tokens"]["login_owner_id"] = json!(format!("synthetic-owner-{subject}"));
        let bytes = serde_json::to_vec(&auth).unwrap();
        std::fs::write(&auth_path, &bytes).unwrap();
        let list = gui.ok("gui/provider/list", json!({}));
        assert_eq!(list["liveState"], "current", "{list}");
        assert!(list["syncError"].is_null(), "{list}");
        assert_eq!(std::fs::read(&auth_path).unwrap(), bytes);
        captured.push((
            list["currentProviderId"].as_str().unwrap().to_string(),
            auth,
        ));
    }
    assert_ne!(captured[0].0, captured[1].0);
    let archive: Value = serde_json::from_slice(
        &std::fs::read(gui.root.path().join("store/codex_oauth_auth.json")).unwrap(),
    )
    .unwrap();
    for (_, auth) in &captured {
        let account = archive["accounts"]
            .as_object()
            .unwrap()
            .values()
            .find(|account| account["id_token"] == auth["tokens"]["id_token"])
            .expect("captured account must be persisted");
        for field in ["oauth_provenance", "login_owner_id"] {
            assert_eq!(account[field], auth["tokens"][field]);
        }
    }
    for (index, (id, original)) in captured.iter().enumerate() {
        switch_gui(&gui, id, &format!("metadata-switch-{index}"));
        let restored: Value = serde_json::from_slice(&std::fs::read(&auth_path).unwrap()).unwrap();
        assert_eq!(restored["tokens"], original["tokens"]);
    }
    gui.stop();
    gui.start();
    let list = gui.ok("gui/provider/list", json!({}));
    assert_eq!(list["providers"].as_array().unwrap().len(), 2);
    assert_eq!(list["currentProviderId"], captured[1].0);
    switch_gui(&gui, &captured[1].0, "metadata-after-restart");
    let restored: Value = serde_json::from_slice(&std::fs::read(&auth_path).unwrap()).unwrap();
    assert_eq!(restored["tokens"], captured[1].1["tokens"]);

    let mut inconsistent = restored;
    inconsistent["tokens"]["account_id"] = json!("different-workspace");
    let inconsistent_bytes = serde_json::to_vec(&inconsistent).unwrap();
    std::fs::write(&auth_path, &inconsistent_bytes).unwrap();
    let failed = gui.ok("gui/provider/list", json!({}));
    assert_eq!(failed["liveState"], "unavailable");
    assert_eq!(failed["syncError"], "incomplete_account_credentials");
    assert_eq!(std::fs::read(&auth_path).unwrap(), inconsistent_bytes);
}

#[test]
fn captured_accounts_switch_after_restart_using_their_valid_token_bundles() {
    let mut gui = Gui::new();
    gui.offline = true;
    external_account(&gui, "alice", "workspace", "model-a");
    gui.start();
    let a = gui.ok("gui/provider/list", json!({}))["currentProviderId"]
        .as_str()
        .unwrap()
        .to_string();
    let b_live = external_account(&gui, "bob", "workspace", "model-b");
    let b = gui.ok("gui/provider/list", json!({}))["currentProviderId"]
        .as_str()
        .unwrap()
        .to_string();
    gui.stop();
    gui.start();
    assert_eq!(
        gui.ok("gui/provider/list", json!({}))["currentProviderId"],
        b
    );
    let provider = gui.ok("gui/provider/get", json!({"providerId":a}));
    let plan = gui.ok(
        "gui/provider/preflight",
        json!({"providerId":a,"expectedVersion":provider["version"]}),
    );
    let result = gui.call(
        "gui/provider/apply",
        json!({"providerId":a,"expectedVersion":provider["version"],
        "expectedFingerprint":plan["fingerprint"],"operationId":"restart-account-switch"}),
    );
    if result.get("error").is_some() {
        assert_live_unchanged(&gui, &b_live);
        let receipt = gui.call(
            "gui/operation/get",
            json!({"operationId":"restart-account-switch"}),
        );
        assert_eq!(receipt["error"]["message"], "operation_unknown");
    }
    assert_eq!(result["result"]["status"], "applied", "{result}");
    let auth: Value =
        serde_json::from_slice(&std::fs::read(gui.root.path().join("codex/auth.json")).unwrap())
            .unwrap();
    assert_eq!(auth["tokens"]["refresh_token"], "synthetic-secret-alice");
    switch_gui(&gui, &b, "return-to-bob-after-restart");
}

#[test]
fn timestamp_only_capture_keeps_accounts_switchable_after_restart() {
    let mut gui = Gui::new();
    gui.offline = true;
    external_account(&gui, "alice", "workspace", "model-a");
    gui.start();
    let a = gui.ok("gui/provider/list", json!({}))["currentProviderId"]
        .as_str()
        .unwrap()
        .to_string();
    let auth_path = gui.root.path().join("codex/auth.json");
    let mut auth: Value = serde_json::from_slice(&std::fs::read(&auth_path).unwrap()).unwrap();
    auth["last_refresh"] = json!("2024-01-02T00:00:00Z");
    std::fs::write(&auth_path, serde_json::to_vec(&auth).unwrap()).unwrap();
    assert_eq!(
        gui.ok("gui/provider/list", json!({}))["currentProviderId"],
        a
    );
    external_account(&gui, "bob", "workspace", "model-b");
    let b = gui.ok("gui/provider/list", json!({}))["currentProviderId"]
        .as_str()
        .unwrap()
        .to_string();
    switch_gui(&gui, &a, "timestamp-before-restart");
    switch_gui(&gui, &b, "timestamp-back-to-b");
    gui.stop();
    gui.start();
    switch_gui(&gui, &a, "timestamp-after-restart");
    let switched: Value = serde_json::from_slice(&std::fs::read(&auth_path).unwrap()).unwrap();
    assert_eq!(switched["tokens"], auth["tokens"]);
    assert_eq!(
        gui.ok("gui/provider/list", json!({}))["currentProviderId"],
        a
    );
}

#[test]
fn legacy_account_refresh_failure_is_reported_before_the_switch_starts() {
    let mut gui = Gui::new();
    gui.offline = true;
    external_account(&gui, "alice", "workspace", "model-a");
    gui.start();
    let a = gui.ok("gui/provider/list", json!({}))["currentProviderId"]
        .as_str()
        .unwrap()
        .to_string();
    let b_live = external_account(&gui, "bob", "workspace", "model-b");
    let b = gui.ok("gui/provider/list", json!({}))["currentProviderId"]
        .as_str()
        .unwrap()
        .to_string();
    gui.stop();
    let store_path = gui.root.path().join("store/codex_oauth_auth.json");
    let mut store: Value = serde_json::from_slice(&std::fs::read(&store_path).unwrap()).unwrap();
    for account in store["accounts"].as_object_mut().unwrap().values_mut() {
        account
            .as_object_mut()
            .unwrap()
            .remove("cached_access_token");
    }
    std::fs::write(&store_path, serde_json::to_vec(&store).unwrap()).unwrap();
    gui.start();
    assert_eq!(
        gui.ok("gui/provider/list", json!({}))["currentProviderId"],
        b
    );
    let provider = gui.ok("gui/provider/get", json!({"providerId":a}));
    let plan = gui.ok(
        "gui/provider/preflight",
        json!({"providerId":a,"expectedVersion":provider["version"]}),
    );
    let request = json!({"providerId":a,"expectedVersion":provider["version"],
        "expectedFingerprint":plan["fingerprint"],"operationId":"legacy-offline-switch"});
    for _ in 0..2 {
        let failure = gui.call("gui/provider/apply", request.clone());
        assert_eq!(
            failure["error"]["message"], "account_prepare_network_failed",
            "{failure}"
        );
        assert_live_unchanged(&gui, &b_live);
    }
    assert_eq!(
        gui.ok("gui/provider/list", json!({}))["currentProviderId"],
        b
    );
}

#[cfg(windows)]
#[test]
fn readonly_live_files_refuse_switch_before_recording_an_operation() {
    let mut gui = Gui::new();
    gui.offline = true;
    external_account(&gui, "alice", "workspace", "model-a");
    gui.start();
    let a = gui.ok("gui/provider/list", json!({}))["currentProviderId"]
        .as_str()
        .unwrap()
        .to_string();
    let mut before = external_account(&gui, "bob", "workspace", "model-b");
    let b = gui.ok("gui/provider/list", json!({}))["currentProviderId"]
        .as_str()
        .unwrap()
        .to_string();
    for (index, name) in ["auth.json", "config.toml"].iter().enumerate() {
        let id = if index == 0 { &a } else { &b };
        let provider = gui.ok("gui/provider/get", json!({"providerId":id}));
        let plan = gui.ok(
            "gui/provider/preflight",
            json!({"providerId":id,"expectedVersion":provider["version"]}),
        );
        let request = json!({"providerId":id,"expectedVersion":provider["version"],
            "expectedFingerprint":plan["fingerprint"],"operationId":format!("readonly-{index}")});
        let path = gui.root.path().join("codex").join(name);
        let original = std::fs::metadata(&path).unwrap().permissions();
        let mut readonly = original.clone();
        readonly.set_readonly(true);
        std::fs::set_permissions(&path, readonly).unwrap();
        let preflight = gui.call(
            "gui/provider/preflight",
            json!({"providerId":id,"expectedVersion":provider["version"]}),
        );
        let first = gui.call("gui/provider/apply", request.clone());
        let retry = gui.call("gui/provider/apply", request.clone());
        let protected = std::fs::metadata(&path).unwrap().permissions().readonly();
        let unchanged = (
            std::fs::read(gui.root.path().join("codex/config.toml")).unwrap(),
            std::fs::read(gui.root.path().join("codex/auth.json")).unwrap(),
        );
        std::fs::set_permissions(&path, original).unwrap();
        for response in [preflight, first, retry] {
            assert_eq!(
                response["error"]["message"], "live_files_readonly",
                "{response}"
            );
        }
        assert!(
            protected,
            "A switch must keep the caller's readonly attribute."
        );
        assert_eq!(unchanged, before);
        assert_eq!(gui.ok("gui/provider/apply", request)["status"], "applied");
        before = (
            std::fs::read(gui.root.path().join("codex/config.toml")).unwrap(),
            std::fs::read(gui.root.path().join("codex/auth.json")).unwrap(),
        );
    }
}

#[test]
fn workspaces_of_one_user_are_separate_accounts_and_switching_rewrites_auth() {
    let mut gui = Gui::new();
    external_account(&gui, "alice", "plus-workspace", "model-a");
    gui.start();
    let plus = gui.ok("gui/provider/list", json!({}))["currentProviderId"]
        .as_str()
        .unwrap()
        .to_string();
    external_account(&gui, "alice", "team-workspace", "model-a");
    let list = gui.ok("gui/provider/list", json!({}));
    let team = list["currentProviderId"].as_str().unwrap().to_string();
    assert_eq!(list["providers"].as_array().unwrap().len(), 2, "{list}");
    assert_ne!(plus, team);
    let workspace = || {
        let auth: Value = serde_json::from_slice(
            &std::fs::read(gui.root.path().join("codex/auth.json")).unwrap(),
        )
        .unwrap();
        auth["tokens"]["account_id"]
            .as_str()
            .unwrap_or("")
            .to_string()
    };
    switch_gui(&gui, &plus, "to-plus");
    assert_eq!(workspace(), "plus-workspace");
    switch_gui(&gui, &team, "to-team");
    assert_eq!(workspace(), "team-workspace");
}

#[test]
fn chatgpt_session_model_choice_returns_after_switching_away() {
    let mut gui = Gui::new();
    external_account(&gui, "alice", "team-workspace", "model-a");
    gui.start();
    let account = gui.ok("gui/provider/list", json!({}))["currentProviderId"]
        .as_str()
        .unwrap()
        .to_string();
    let api = gui.ok("gui/provider/save", save("api"));
    assert_eq!(api["globalApplied"], false);
    // MyCodex writes the chosen model and effort through the App Server.
    let path = gui.root.path().join("codex/config.toml");
    let mut doc: toml_edit::DocumentMut = gui.config().parse().unwrap();
    doc["model"] = toml_edit::value("gpt-chosen");
    doc["model_reasoning_effort"] = toml_edit::value("xhigh");
    std::fs::write(&path, doc.to_string()).unwrap();
    switch_gui(&gui, "api", "to-api");
    let config: toml::Value = gui.config().parse().unwrap();
    assert_eq!(config["model"].as_str(), Some("model-a"), "{config}");
    assert!(config.get("model_reasoning_effort").is_none(), "{config}");
    switch_gui(&gui, &account, "to-account");
    let config: toml::Value = gui.config().parse().unwrap();
    assert_eq!(config["model"].as_str(), Some("gpt-chosen"), "{config}");
    assert_eq!(config["model_reasoning_effort"].as_str(), Some("xhigh"));
}

#[test]
fn third_party_catalog_does_not_inherit_the_codex_model_cache() {
    let mut gui = Gui::new();
    // Codex's own cache hides gpt-5.5 and announces its retirement.
    std::fs::write(
        gui.root.path().join("codex/models_cache.json"),
        json!({"client_version":"0.162.1","models":[{"slug":"gpt-5.5","display_name":"GPT-5.5",
            "visibility":"hide","tool_mode":"code_mode_only",
            "upgrade":{"model":"gpt-6.1-sol","retirement_at":"2026-10-14T19:00:00Z"}}]})
        .to_string(),
    )
    .unwrap();
    gui.start();
    let mut routed = save("routed");
    routed["kind"] = json!("chat_completions");
    gui.ok("gui/provider/save", routed);
    let config: toml::Value = gui.config().parse().unwrap();
    let catalog = config["model_catalog_json"].as_str().unwrap();
    let catalog = std::fs::read_to_string(gui.root.path().join("codex").join(catalog))
        .or_else(|_| std::fs::read_to_string(catalog))
        .unwrap();
    let catalog: Value = serde_json::from_str(&catalog).unwrap();
    let entry = catalog["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["slug"] == "model-a")
        .unwrap_or_else(|| panic!("{catalog}"));
    assert_ne!(entry["visibility"], "hide", "{entry}");
    assert!(entry.get("upgrade").is_none_or(Value::is_null), "{entry}");
    assert_ne!(entry["tool_mode"], "code_mode_only", "{entry}");
}

#[test]
fn auto_capture_unknown_live_keeps_saved_list_and_refuses_stale_edit() {
    let mut gui = Gui::new();
    external_api(&gui, "synthetic-secret-a", "model-a");
    gui.start();
    let initial = gui.ok("gui/provider/list", json!({}));
    let id = initial["currentProviderId"].as_str().unwrap();
    std::fs::write(gui.root.path().join("codex/config.toml"), "[broken").unwrap();
    let result = gui.ok("gui/provider/list", json!({}));
    assert_eq!(result["liveState"], "unavailable");
    assert_eq!(result["currentProviderId"], "");
    assert_eq!(result["providers"].as_array().unwrap().len(), 1);
    assert_eq!(
        gui.ok("gui/provider/get", json!({"providerId":id}))["model"],
        "model-a"
    );
    assert_eq!(
        gui.call("gui/provider/save", save(id))["error"]["message"],
        "invalid_live_config"
    );
    gui.stop();
    gui.start();
    assert_eq!(
        gui.ok("gui/provider/list", json!({}))["liveState"],
        "unavailable"
    );
}

#[test]
fn auto_capture_keeps_a_command_credential_and_switches_away_and_back() {
    let mut gui = Gui::new();
    let config = "model='relay-model'\nmodel_provider='relay'\n[model_providers.relay]\nname='Relay'\nbase_url='http://127.0.0.1:4912/v1/relay'\nwire_api='responses'\nrequires_openai_auth=false\nhttp_headers={x-relay-actor='command-auth-v1'}\n[model_providers.relay.auth]\ncommand='C:\\Relay\\relay-hook.exe'\nargs=['--codex-provider-auth-v1']\ntimeout_ms=3000\n";
    std::fs::write(gui.root.path().join("codex/config.toml"), config).unwrap();
    std::fs::write(gui.root.path().join("codex/auth.json"), "{}").unwrap();
    let external = (config.as_bytes().to_vec(), b"{}".to_vec());
    gui.start();
    let listed = gui.ok("gui/provider/list", json!({}));
    assert_eq!(listed["liveState"], "current", "{listed}");
    let relay = listed["currentProviderId"].as_str().unwrap().to_string();
    assert!(!relay.is_empty(), "{listed}");
    assert_live_unchanged(&gui, &external);

    gui.ok("gui/provider/save", save("direct"));
    switch_gui(&gui, "direct", "to-direct");
    // The external table stays as user content; the route no longer selects it.
    let live: toml::Value = gui.config().parse().unwrap();
    let selected = live["model_provider"].as_str().unwrap();
    assert_ne!(selected, "relay", "{live}");
    assert!(
        live["model_providers"][selected].get("auth").is_none(),
        "{live}"
    );
    switch_gui(&gui, &relay, "to-relay");
    let live: toml::Value = gui.config().parse().unwrap();
    let selected = live["model_provider"].as_str().unwrap();
    let table = &live["model_providers"][selected];
    assert_eq!(
        table["base_url"].as_str(),
        Some("http://127.0.0.1:4912/v1/relay")
    );
    assert_eq!(
        table["auth"]["command"].as_str(),
        Some("C:\\Relay\\relay-hook.exe")
    );
    assert_eq!(
        table["auth"]["args"][0].as_str(),
        Some("--codex-provider-auth-v1")
    );
    assert_eq!(
        table["http_headers"]["x-relay-actor"].as_str(),
        Some("command-auth-v1")
    );
    assert!(table.get("experimental_bearer_token").is_none(), "{live}");
    assert!(table.get("requires_openai_auth").is_none(), "{live}");
    assert_eq!(
        gui.ok("gui/provider/list", json!({}))["currentProviderId"],
        relay
    );
}

#[test]
fn auto_capture_external_direct_retires_old_route_without_restoring_backup() {
    let mut gui = Gui::new();
    gui.start();
    gui.ok("gui/provider/save", save("direct"));
    let mut edit = save("routed");
    edit["kind"] = json!("chat_completions");
    gui.ok("gui/provider/save", edit);
    switch_gui(&gui, "routed", "route");
    let self_route = gui.ok("gui/provider/list", json!({}));
    assert_eq!(self_route["providers"].as_array().unwrap().len(), 2);
    assert_eq!(self_route["route"]["accepting"], true);
    let external = external_api(&gui, "synthetic-secret-external", "external-model");
    let captured = gui.ok("gui/provider/list", json!({}));
    assert_eq!(captured["route"]["running"], false);
    assert_eq!(captured["route"]["takeover"], false);
    assert_eq!(captured["providers"].as_array().unwrap().len(), 3);
    assert_live_unchanged(&gui, &external);
    gui.stop();
    gui.start();
    assert_eq!(
        gui.ok("gui/provider/list", json!({}))["currentProviderId"],
        captured["currentProviderId"]
    );
    assert_live_unchanged(&gui, &external);
}

#[test]
fn auto_capture_uses_effective_credentials_and_preserves_private_url_on_edit() {
    let mut gui = Gui::new();
    external_account(&gui, "unused", "workspace", "model-a");
    let path = gui.root.path().join("codex/config.toml");
    let config = "model='model-a'\nmodel_provider='external'\n[model_providers.external]\nbase_url='https://external.invalid/v1?key=synthetic-secret-query'\nwire_api='responses'\nrequires_openai_auth=false\nenv_key='MYCODEX_SYNTHETIC_CAPTURE_KEY'\nexperimental_bearer_token='synthetic-secret-unused'\n";
    std::fs::write(&path, config).unwrap();
    gui.start();
    let first = gui.ok("gui/provider/list", json!({}));
    let id = first["currentProviderId"].as_str().unwrap();
    assert_eq!(first["providers"][0]["kind"], "responses");
    assert_eq!(
        gui.ok("gui/account/list", json!({}))["accounts"],
        json!([]),
        "unused auth.json is not a login to import"
    );
    assert_eq!(gui.config(), config);
    std::fs::write(
        &path,
        config.replace("synthetic-secret-unused", "synthetic-secret-other"),
    )
    .unwrap();
    let list = gui.ok("gui/provider/list", json!({}));
    assert_eq!(
        list["currentProviderId"], id,
        "env reference takes precedence over bearer"
    );
    let mut edit = gui.ok("gui/provider/get", json!({"providerId":id}));
    edit["expectedVersion"] = edit["version"].clone();
    edit["name"] = json!("Renamed");
    gui.ok("gui/provider/save", edit);
    assert!(gui.config().contains("key=synthetic-secret-query"));
    let parsed: toml::Value = toml::from_str(&gui.config()).unwrap();
    assert_eq!(
        parsed["model_providers"]["external"]["requires_openai_auth"].as_bool(),
        Some(false)
    );
    std::fs::write(
        &path,
        config.replace(
            "MYCODEX_SYNTHETIC_CAPTURE_KEY",
            "MYCODEX_SYNTHETIC_MISSING_KEY",
        ),
    )
    .unwrap();
    let unavailable = gui.ok("gui/provider/list", json!({}));
    assert_eq!(unavailable["syncError"], "credential_reference_unavailable");
    assert_eq!(unavailable["currentProviderId"], "");
    assert_eq!(unavailable["providers"].as_array().unwrap().len(), 1);
}

#[test]
fn missing_live_credentials_allow_save_and_confirmed_recovery_only() {
    for previous in ["none", "direct", "proxy"] {
        for routed in [false, true] {
            let mut gui = Gui::new();
            if previous == "direct" {
                external_api(&gui, "synthetic-secret-before", "old-model");
            }
            gui.start();
            if previous == "proxy" {
                let mut input = save("previous-route");
                input["kind"] = json!("chat_completions");
                gui.ok("gui/provider/save", input);
            }
            let old_rows = gui.ok("gui/provider/list", json!({}))["providers"].clone();
            let original = "# preserve global settings\nmodel='old-model'\nmodel_provider='external'\napproval_policy='never'\n[model_providers.external]\nbase_url='https://external.invalid/v1'\nwire_api='responses'\nenv_key='MYCODEX_SYNTHETIC_MISSING_KEY'\n[mcp_servers.local]\ncommand='synthetic-tool'\n";
            let auth = "{\"OPENAI_API_KEY\":\"synthetic-secret-unrelated\"}";
            std::fs::write(gui.root.path().join("codex/config.toml"), original).unwrap();
            std::fs::write(gui.root.path().join("codex/auth.json"), auth).unwrap();
            let mut input = save("recovery");
            if routed {
                input["kind"] = json!("chat_completions");
            }
            let view = gui.ok("gui/config/provider/view", input.clone());
            let mut with_editor = input.clone();
            with_editor["editor"] = json!({"base":view["text"],"text":format!("sandbox_mode='read-only'\n{}",view["text"].as_str().unwrap())});
            assert_eq!(
                gui.call("gui/provider/save", with_editor)["error"]["message"],
                "credential_recovery_confirmation_required"
            );
            assert_eq!(gui.config(), original);
            let saved = gui.ok("gui/provider/save", input);
            assert_eq!(saved["globalApplied"], false);
            assert_eq!(saved["recoveryRequired"], true);
            assert_eq!(gui.config(), original);
            assert_eq!(
                std::fs::read_to_string(gui.root.path().join("codex/auth.json")).unwrap(),
                auth
            );
            let plan = gui.ok(
                "gui/provider/preflight",
                json!({"providerId":"recovery","expectedVersion":saved["version"]}),
            );
            assert_eq!(plan["recoveryRequired"], true);
            let mut apply = json!({"providerId":"recovery","expectedVersion":plan["version"],"expectedFingerprint":plan["fingerprint"],"operationId":"recover"});
            assert_eq!(
                gui.call("gui/provider/apply", apply.clone())["error"]["message"],
                "credential_recovery_confirmation_required"
            );
            assert_eq!(gui.config(), original);
            apply["confirmCredentialRecovery"] = json!(true);
            std::fs::write(
                gui.root.path().join("codex/config.toml"),
                format!("{original}# external edit\n"),
            )
            .unwrap();
            assert_eq!(
                gui.call("gui/provider/apply", apply.clone())["error"]["message"],
                "config_conflict"
            );
            std::fs::write(gui.root.path().join("codex/config.toml"), original).unwrap();
            // A failed backup must leave the live files and existing providers untouched.
            let backup = gui.root.path().join("store").join(format!(
                "credentials-before-recovery-{}.json",
                plan["fingerprint"].as_str().unwrap()
            ));
            std::fs::create_dir(&backup).unwrap();
            assert_eq!(
                gui.call("gui/provider/apply", apply.clone())["error"]["message"],
                "config_backup_failed"
            );
            assert_eq!(gui.config(), original);
            std::fs::remove_dir(&backup).unwrap();
            let receipt = gui.ok("gui/provider/apply", apply.clone());
            assert_eq!(receipt["status"], "applied");
            assert_eq!(gui.ok("gui/provider/apply", apply), receipt);
            let stored: Value = serde_json::from_slice(&std::fs::read(&backup).unwrap()).unwrap();
            assert_eq!(stored["config"], original);
            assert_eq!(stored["auth"], auth);
            assert!(gui.config().contains("approval_policy='never'"));
            assert!(gui.config().contains("synthetic-tool"));
            let after = gui.ok("gui/provider/list", json!({}));
            assert_eq!(after["currentProviderId"], "recovery");
            assert_eq!(after["syncError"], Value::Null);
            for old in old_rows.as_array().unwrap() {
                assert!(
                    after["providers"].as_array().unwrap().contains(old),
                    "old archived credentials must not be overwritten"
                );
            }
            gui.stop();
            gui.start();
            assert_eq!(
                gui.ok("gui/provider/list", json!({}))["currentProviderId"],
                "recovery"
            );
            assert!(backup.exists());
        }
    }
}

#[test]
fn auto_capture_distinguishes_saved_variants_of_one_identity() {
    let mut gui = Gui::new();
    gui.start();
    let mut a = save("variant-a");
    a["models"] = json!([]);
    let mut b = a.clone();
    b["id"] = json!("variant-b");
    b["name"] = json!("variant-b");
    b["model"] = json!("model-b");
    gui.ok("gui/provider/save", a);
    gui.ok("gui/provider/save", b);
    switch_gui(&gui, "variant-b", "activate-b");
    let b_config = gui.config();
    switch_gui(&gui, "variant-a", "activate-a");
    // External tools may change the display label without changing the route.
    std::fs::write(
        gui.root.path().join("codex/config.toml"),
        b_config.replace("variant-b", "External display label"),
    )
    .unwrap();
    let current = gui.ok("gui/provider/list", json!({}));
    assert_eq!(current["currentProviderId"], "variant-b");
    assert_eq!(current["providers"].as_array().unwrap().len(), 2);
}

#[test]
fn auto_capture_retries_partial_private_commits_without_duplicating_login_or_provider() {
    let mut gui = Gui::new();
    gui.start();
    let db = rusqlite::Connection::open(gui.root.path().join("store/cc-switch.db")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_capture BEFORE INSERT ON providers BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;").unwrap();
    let original = external_account(&gui, "partial", "team", "model-a");
    let failed = gui.ok("gui/provider/list", json!({}));
    assert_eq!(failed["liveState"], "unavailable");
    assert_eq!(failed["providers"].as_array().unwrap().len(), 0);
    assert_eq!(
        gui.ok("gui/account/list", json!({}))["accounts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_live_unchanged(&gui, &original);
    db.execute_batch("DROP TRIGGER fail_capture; CREATE TRIGGER fail_current BEFORE UPDATE OF is_current ON providers WHEN NEW.is_current=1 BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;").unwrap();
    let failed = gui.ok("gui/provider/list", json!({}));
    assert_eq!(failed["liveState"], "unavailable");
    assert_eq!(failed["providers"].as_array().unwrap().len(), 1);
    assert_live_unchanged(&gui, &original);
    db.execute_batch("DROP TRIGGER fail_current;").unwrap();
    let recovered = gui.ok("gui/provider/list", json!({}));
    assert_eq!(recovered["liveState"], "current");
    assert_eq!(recovered["providers"].as_array().unwrap().len(), 1);
    assert_eq!(
        gui.ok("gui/account/list", json!({}))["accounts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_live_unchanged(&gui, &original);
}

fn mcp_server<'a>(list: &'a Value, id: &str) -> &'a Value {
    list["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("{id} is listed"))
}

#[test]
fn gui_mcp_follows_the_codex_file_survives_switches_and_requires_a_fresh_version() {
    let mut gui = Gui::new();
    let path = gui.root.path().join("codex/config.toml");
    let initial = "model='test'\n[mcp_servers.remote]\nurl='https://example.invalid/mcp'\nhttp_headers={Authorization='mcp-private-marker'}\nextension={nested=[{keep=true}],empty=[]}\n[mcp_servers.local]\ncommand='never-executed'\nenv={TOKEN='mcp-private-marker'}\n";
    std::fs::write(&path, initial).unwrap();
    gui.start();
    let list = gui.ok("gui/mcp/list", json!({}));
    assert_eq!(
        list["servers"].as_array().unwrap().len(),
        2,
        "list follows the file"
    );
    assert_eq!(list["externalChangesPending"], false);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        initial,
        "following the file never writes it"
    );
    let remote = mcp_server(&list, "remote");
    assert_eq!(remote["config"]["type"], "http");
    assert_eq!(
        remote["config"]["http_headers"]["Authorization"],
        "mcp-private-marker"
    );
    assert_eq!(remote["config"]["extension"]["nested"][0]["keep"], true);
    assert!(remote["config"].get("headers").is_none());
    assert_eq!(remote["apps"]["codex"], true);
    assert_eq!(remote["apps"]["claude"], false);
    gui.ok("gui/provider/save", save("mcp-a"));
    gui.ok("gui/provider/save", save("mcp-b"));
    switch_gui(&gui, "mcp-b", "mcp-switch-b");
    switch_gui(&gui, "mcp-a", "mcp-switch-a");
    let live: toml::Value = toml::from_str(&gui.config()).unwrap();
    for server in ["local", "remote"] {
        assert!(live["mcp_servers"][server].get("type").is_none());
    }
    assert_eq!(
        live["mcp_servers"]["remote"]["extension"]["nested"][0]["keep"].as_bool(),
        Some(true)
    );
    assert_eq!(
        live["mcp_servers"]["local"]["env"]["TOKEN"].as_str(),
        Some("mcp-private-marker")
    );

    let list = gui.ok("gui/mcp/list", json!({}));
    let mut edited = mcp_server(&list, "remote")["config"].clone();
    edited["url"] = json!("https://edited.invalid/mcp");
    gui.ok(
        "gui/mcp/save",
        json!({"serverId":"remote","config":edited,"expectedVersion":list["version"]}),
    );
    assert_eq!(
        gui.call(
            "gui/mcp/delete",
            json!({"serverId":"local","expectedVersion":list["version"]})
        )["error"]["message"],
        "version_conflict"
    );

    // An edit made outside MyCodex wins, and a switch projects it instead of the older copy.
    let list = gui.ok("gui/mcp/list", json!({}));
    std::fs::write(
        &path,
        gui.config()
            .replace("https://edited.invalid/mcp", "https://external.invalid/mcp"),
    )
    .unwrap();
    assert_eq!(
        gui.call(
            "gui/mcp/save",
            json!({"serverId":"remote","config":edited,"expectedVersion":list["version"]})
        )["error"]["message"],
        "version_conflict"
    );
    switch_gui(&gui, "mcp-b", "external-edit-switch");
    let list = gui.ok("gui/mcp/list", json!({}));
    assert_eq!(
        mcp_server(&list, "remote")["config"]["url"],
        "https://external.invalid/mcp"
    );
    assert!(gui.config().contains("https://external.invalid/mcp"));

    // Disabled means not in the file; the row stays and survives switches.
    gui.ok("gui/mcp/toggle",json!({"serverId":"remote","app":"codex","enabled":false,"expectedVersion":list["version"]}));
    let list = gui.ok("gui/mcp/list", json!({}));
    let remote = mcp_server(&list, "remote");
    assert_eq!(remote["enabled"], false);
    assert_eq!(remote["apps"]["codex"], false);
    assert!(!gui.config().contains("mcp_servers.remote"));
    switch_gui(&gui, "mcp-a", "disabled-switch");
    assert!(!gui.config().contains("mcp_servers.remote"));

    // Written back outside MyCodex, even with Codex's own `enabled = false`.
    std::fs::write(
        &path,
        format!(
            "{}\n[mcp_servers.remote]\nurl='https://external.invalid/mcp'\nenabled=false\n",
            gui.config()
        ),
    )
    .unwrap();
    let list = gui.ok("gui/mcp/list", json!({}));
    assert_eq!(mcp_server(&list, "remote")["enabled"], false);
    assert!(mcp_server(&list, "remote")["config"].get("enabled") == Some(&json!(false)));
    gui.ok(
        "gui/mcp/toggle",
        json!({"serverId":"remote","app":"codex","enabled":true,"expectedVersion":list["version"]}),
    );
    let live: toml::Value = toml::from_str(&gui.config()).unwrap();
    assert!(live["mcp_servers"]["remote"].get("enabled").is_none());
    let list = gui.ok("gui/mcp/list", json!({}));
    assert_eq!(mcp_server(&list, "remote")["enabled"], true);

    // Removed from the file outside MyCodex: off, row kept.
    let mut without_local: toml::Table = toml::from_str(&gui.config()).unwrap();
    without_local["mcp_servers"]
        .as_table_mut()
        .unwrap()
        .remove("local");
    std::fs::write(&path, toml::to_string(&without_local).unwrap()).unwrap();
    let list = gui.ok("gui/mcp/list", json!({}));
    assert_eq!(mcp_server(&list, "local")["enabled"], false);
    gui.ok(
        "gui/mcp/delete",
        json!({"serverId":"local","expectedVersion":list["version"]}),
    );
    switch_gui(&gui, "mcp-a", "deleted-switch");
    let live: toml::Value = toml::from_str(&gui.config()).unwrap();
    assert!(live["mcp_servers"].get("local").is_none());
    assert_eq!(
        live["mcp_servers"]["remote"]["url"].as_str(),
        Some("https://external.invalid/mcp")
    );
    assert!(!gui.root.path().join("home/.claude.json").exists());
    assert!(!gui.root.path().join("home/.gemini").exists());
}

#[test]
fn gui_mcp_deleting_a_server_disabled_in_the_file_removes_it_for_good() {
    let mut gui = Gui::new();
    let path = gui.root.path().join("codex/config.toml");
    std::fs::write(
        &path,
        "model='test'\n[mcp_servers.off]\ncommand='never-executed'\nenabled=false\n",
    )
    .unwrap();
    gui.start();
    let list = gui.ok("gui/mcp/list", json!({}));
    assert_eq!(mcp_server(&list, "off")["enabled"], false);
    gui.ok(
        "gui/mcp/delete",
        json!({"serverId":"off","expectedVersion":list["version"]}),
    );
    assert!(!gui.config().contains("mcp_servers.off"));
    let list = gui.ok("gui/mcp/list", json!({}));
    assert!(
        list["servers"].as_array().unwrap().is_empty(),
        "a deleted server is not followed back in"
    );
}

#[test]
fn gui_mcp_manages_another_application_only_after_it_is_allowed() {
    let mut gui = Gui::new();
    let claude = gui.root.path().join("home/.claude.json");
    std::fs::write(
        gui.root.path().join("codex/config.toml"),
        "model='test'\n[mcp_servers.shared]\ncommand='shared-command'\n",
    )
    .unwrap();
    std::fs::write(
        &claude,
        r#"{"keep":1,"mcpServers":{"claude-only":{"command":"npx"}}}"#,
    )
    .unwrap();
    gui.start();
    let list = gui.ok("gui/mcp/list", json!({}));
    let claude_app = list["applications"]
        .as_array()
        .unwrap()
        .iter()
        .find(|app| app["id"] == "claude")
        .unwrap();
    assert_eq!(claude_app["detected"], true);
    assert_eq!(claude_app["authorized"], false);
    assert_eq!(
        list["servers"].as_array().unwrap().len(),
        1,
        "Claude is not followed yet"
    );
    assert_eq!(
        gui.call("gui/mcp/toggle",json!({"serverId":"shared","app":"claude","enabled":true,"expectedVersion":list["version"]}))["error"]["message"],
        "mcp_app_not_authorized"
    );
    assert_eq!(
        gui.call(
            "gui/mcp/apps/set",
            json!({"app":"gemini","authorized":true,"expectedVersion":list["version"]})
        )["error"]["message"],
        "mcp_app_not_detected"
    );

    gui.ok(
        "gui/mcp/apps/set",
        json!({"app":"claude","authorized":true,"expectedVersion":list["version"]}),
    );
    let owner = gui.root.path().join("home/MyCodex/mcp-app-owner.json");
    if cfg!(windows) {
        assert!(owner.exists(), "the store claims the other applications");
    }
    let list = gui.ok("gui/mcp/list", json!({}));
    assert_eq!(mcp_server(&list, "claude-only")["apps"]["claude"], true);
    assert_eq!(
        mcp_server(&list, "claude-only")["enabled"],
        false,
        "not for Codex"
    );
    gui.ok("gui/mcp/toggle",json!({"serverId":"shared","app":"claude","enabled":true,"expectedVersion":list["version"]}));
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&claude).unwrap()).unwrap();
    assert_eq!(written["keep"], 1);
    assert_eq!(written["mcpServers"]["shared"]["command"], "shared-command");
    assert!(
        gui.config().contains("mcp_servers.shared"),
        "Codex keeps its copy"
    );

    let list = gui.ok("gui/mcp/list", json!({}));
    gui.ok("gui/mcp/toggle",json!({"serverId":"shared","app":"claude","enabled":false,"expectedVersion":list["version"]}));
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&claude).unwrap()).unwrap();
    assert!(written["mcpServers"].get("shared").is_none());

    let list = gui.ok("gui/mcp/list", json!({}));
    let before = std::fs::read_to_string(&claude).unwrap();
    gui.ok(
        "gui/mcp/apps/set",
        json!({"app":"claude","authorized":false,"expectedVersion":list["version"]}),
    );
    let list = gui.ok("gui/mcp/list", json!({}));
    assert_eq!(mcp_server(&list, "claude-only")["apps"]["claude"], false);
    assert_eq!(
        std::fs::read_to_string(&claude).unwrap(),
        before,
        "withdrawing leaves Claude's file as it is"
    );
    assert!(!owner.exists(), "the claim goes with the last application");
}

#[test]
fn gui_mcp_an_edit_waiting_for_another_application_blocks_writes_until_it_arrives_or_is_dropped() {
    let mut gui = Gui::new();
    let claude = gui.root.path().join("home/.claude.json");
    let codex = gui.root.path().join("codex/config.toml");
    std::fs::write(
        &codex,
        "model='test'\n[mcp_servers.shared]\ncommand='old'\n",
    )
    .unwrap();
    std::fs::write(&claude, r#"{"mcpServers":{}}"#).unwrap();
    gui.start();
    let list = gui.ok("gui/mcp/list", json!({}));
    gui.ok(
        "gui/mcp/apps/set",
        json!({"app":"claude","authorized":true,"expectedVersion":list["version"]}),
    );
    let list = gui.ok("gui/mcp/list", json!({}));
    gui.ok("gui/mcp/toggle",json!({"serverId":"shared","app":"claude","enabled":true,"expectedVersion":list["version"]}));

    std::fs::write(&claude, "{ broken").unwrap();
    std::fs::write(
        &codex,
        "model='test'\n[mcp_servers.shared]\ncommand='new'\n",
    )
    .unwrap();
    let list = gui.ok("gui/mcp/list", json!({}));
    assert_eq!(list["externalChangesPending"], true);
    assert_eq!(mcp_server(&list, "shared")["config"]["command"], "old");
    assert_eq!(
        gui.call("gui/mcp/toggle",json!({"serverId":"shared","app":"codex","enabled":false,"expectedVersion":list["version"]}))["error"]["message"],
        "mcp_sync_pending"
    );
    assert_eq!(
        gui.call("gui/provider/save", save("one"))["error"]["message"],
        "mcp_sync_pending",
        "the first provider would write the old spec back into config.toml"
    );
    assert!(gui.config().contains("'new'"), "{}", gui.config());

    gui.ok(
        "gui/mcp/apps/set",
        json!({"app":"claude","authorized":false,"expectedVersion":list["version"]}),
    );
    let list = gui.ok("gui/mcp/list", json!({}));
    assert_eq!(list["externalChangesPending"], false);
    assert_eq!(mcp_server(&list, "shared")["config"]["command"], "new");
    assert_eq!(std::fs::read_to_string(&claude).unwrap(), "{ broken");
}

#[test]
fn gui_current_edits_use_fresh_snapshot_and_native_services_preserve_tools_and_secrets() {
    let mut gui = Gui::new();
    std::fs::write(
        gui.root.path().join("codex/config.toml"),
        "model_reasoning_summary = 'detailed'\n[mcp_servers.keep]\ncommand = 'never-executed'\n",
    )
    .unwrap();
    gui.start();
    let first = gui.ok("gui/provider/save", save("one"));
    assert_eq!(first["globalApplied"], true);
    assert_eq!(first["advanced"]["requestHeaders"]["x-special"], "********");
    assert_eq!(first["models"][0]["contextWindow"], 32000);
    assert!(gui.config().contains("mcp_servers.keep"));
    let other = gui.ok("gui/provider/save", save("two"));
    assert_eq!(other["globalApplied"], false);
    let changed = gui.config().replace("model-a", "model-external");
    std::fs::write(gui.root.path().join("codex/config.toml"), changed).unwrap();
    let fresh = gui.ok("gui/provider/get", json!({"providerId":"one"}));
    assert_eq!(fresh["model"], "model-external");
    assert_ne!(fresh["version"], first["version"]);
    let mut edit = save("one");
    edit.as_object_mut().unwrap().remove("apiKey");
    edit["expectedVersion"] = first["version"].clone();
    assert_eq!(
        gui.call("gui/provider/save", edit.clone())["error"]["message"],
        "version_conflict"
    );
    edit["expectedVersion"] = fresh["version"].clone();
    edit["model"] = fresh["model"].clone();
    edit["advanced"] = fresh["advanced"].clone();
    edit.as_object_mut().unwrap().remove("models");
    let saved = gui.ok("gui/provider/save", edit);
    assert_eq!(saved["globalApplied"], true);
    assert_eq!(saved["hasApiKey"], true);
    assert_eq!(saved["models"][0]["extension"], true);
    assert!(gui.config().contains("synthetic-secret-key"));
    assert!(gui.config().contains("synthetic-secret-header"));
    assert!(gui.config().contains("mcp_servers.keep"));
    assert_eq!(
        gui.call(
            "gui/provider/delete",
            json!({"providerId":"one","expectedVersion":saved["version"]})
        )["error"]["message"],
        "provider_in_use"
    );
    assert_eq!(
        std::fs::read_dir(gui.root.path().join("home"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn gui_apply_receipts_presets_copy_delete_and_account_failure_contracts() {
    let mut gui = Gui::new();
    gui.start();
    let presets = gui.ok("gui/preset/list", json!({}));
    assert!(presets["presets"].as_array().unwrap().len() > 50);
    let deep = presets["presets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "DeepSeek")
        .unwrap();
    let mut first = save("one");
    first["presetId"] = deep["id"].clone();
    first["kind"] = deep["kind"].clone();
    first["baseUrl"] = deep["baseUrl"].clone();
    first["model"] = deep["model"].clone();
    first["models"] = deep["models"].clone();
    first["advanced"] = deep["advanced"].clone();
    let first = gui.ok("gui/provider/save", first);
    assert_eq!(first["kind"], deep["kind"]);
    let second = gui.ok("gui/provider/save", save("two"));
    let plan = gui.ok(
        "gui/provider/preflight",
        json!({"providerId":"two","expectedVersion":second["version"]}),
    );
    let apply = json!({"providerId":"two","expectedVersion":plan["version"],"expectedFingerprint":plan["fingerprint"],"operationId":"apply-once"});
    let mut rejected = apply.clone();
    rejected["expectedFingerprint"] = json!("stale");
    assert_eq!(
        gui.call("gui/provider/apply", rejected)["error"]["message"],
        "config_conflict"
    );
    // A known preflight refusal must not poison the operation ID or imply a write.
    let receipt = gui.ok("gui/provider/apply", apply.clone());
    assert_eq!(receipt["status"], "applied");
    assert_eq!(gui.ok("gui/provider/apply", apply), receipt);
    assert_eq!(
        gui.ok("gui/operation/get", json!({"operationId":"apply-once"})),
        receipt
    );
    let one = gui.ok("gui/provider/get", json!({"providerId":"one"}));
    let copied = gui.ok(
        "gui/provider/copy",
        json!({"providerId":"one","expectedVersion":one["version"],"newId":"copy","name":"Copy"}),
    );
    assert_eq!(
        gui.ok(
            "gui/provider/delete",
            json!({"providerId":"copy","expectedVersion":copied["version"]})
        )["accountRemoved"],
        false
    );
    let failed = gui.ok(
        "gui/account/login/start",
        json!({"loginId":"offline-login","targetAccountId":"does-not-exist"}),
    );
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"], "account_not_found");
    assert_eq!(
        gui.ok("gui/account/login/get", json!({"loginId":"offline-login"})),
        failed
    );
    assert!(gui.ok("gui/account/list", json!({}))["accounts"]
        .as_array()
        .unwrap()
        .is_empty());
    for index in 0..34 {
        assert_eq!(
            gui.ok(
                "gui/account/login/start",
                json!({"loginId":format!("bounded-{index}"),"targetAccountId":"does-not-exist"})
            )["status"],
            "failed"
        );
    }
    assert_eq!(
        gui.call("gui/account/login/get", json!({"loginId":"offline-login"}))["error"]["message"],
        "login_not_found"
    );
    gui.stop();
    gui.start();
    assert_eq!(
        gui.call("gui/operation/get", json!({"operationId":"apply-once"}))["error"]["message"],
        "operation_unknown"
    );
    assert_eq!(
        gui.call("gui/account/login/get", json!({"loginId":"offline-login"}))["error"]["message"],
        "login_not_found"
    );
}

/// One local HTTP exchange: returns the base URL and the raw request it received.
fn usage_server(body: &'static str) -> (String, std::sync::mpsc::Receiver<String>) {
    use std::io::Read;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buffer[..n]),
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&request).into_owned());
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });
    (base, rx)
}

#[test]
fn gui_usage_settings_query_a_local_endpoint_and_never_return_secrets() {
    let mut gui = Gui::new();
    gui.start();
    assert!(gui.ok("status", json!({}))["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("providerUsage")));
    gui.ok("gui/provider/save", save("one"));
    let initial = gui.ok("gui/usage/get", json!({"providerId":"one"}));
    assert_eq!(initial["config"], Value::Null);
    assert_eq!(initial["detected"], Value::Null);
    assert_eq!(initial["providerName"], "one");
    assert_eq!(
        gui.call("gui/usage/query", json!({"providerId":"one"}))["error"]["message"],
        "usage_not_configured"
    );
    let version = gui.ok("gui/provider/get", json!({"providerId":"one"}))["version"].clone();
    let (base, requests) = usage_server(r#"{"balance":12.5,"is_active":true}"#);
    let saved = gui.ok(
        "gui/usage/save",
        json!({"providerId":"one","enabled":true,"templateType":"general","baseUrl":base,
            "apiKey":"synthetic-secret-usage","timeout":5,"autoQueryInterval":0}),
    );
    assert_eq!(saved["config"]["templateType"], "general");
    assert_eq!(saved["config"]["hasApiKey"], true);
    assert_eq!(saved["config"]["baseUrl"], json!(base));
    assert_eq!(saved["config"]["autoQueryInterval"], 0);
    assert_eq!(
        saved["config"]["code"],
        Value::Null,
        "built-in scripts stay in the backend"
    );
    assert_eq!(
        gui.ok("gui/provider/get", json!({"providerId":"one"}))["version"],
        version,
        "usage settings must not invalidate an open provider edit"
    );
    let result = gui.ok("gui/usage/query", json!({"providerId":"one"}));
    assert_eq!(result["success"], true, "{result}");
    assert_eq!(result["data"][0]["remaining"], 12.5);
    assert_eq!(result["data"][0]["unit"], "USD");
    let request = requests
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    assert!(request.starts_with("GET /user/balance "), "{request}");
    assert!(request.contains("Bearer synthetic-secret-usage"));

    // An omitted secret is kept; a disabled query is refused.
    let kept = gui.ok(
        "gui/usage/save",
        json!({"providerId":"one","enabled":false,"templateType":"newapi","baseUrl":base,"userId":"42"}),
    );
    assert_eq!(kept["config"]["hasApiKey"], true);
    assert_eq!(kept["config"]["userId"], "42");
    assert_eq!(
        gui.call("gui/usage/query", json!({"providerId":"one"}))["error"]["message"],
        "usage_not_configured"
    );
    for (params, error) in [
        (
            json!({"providerId":"one","enabled":true,"templateType":"github_copilot"}),
            "invalid_params",
        ),
        (
            json!({"providerId":"one","enabled":true,"templateType":"custom"}),
            "invalid_params",
        ),
        (
            json!({"providerId":"one","enabled":true,"templateType":"general","timeout":0}),
            "invalid_params",
        ),
        (
            json!({"providerId":"one","enabled":true,"templateType":"general","baseUrl":"https://user:pw@example.invalid"}),
            "invalid_base_url",
        ),
        (
            json!({"providerId":"missing","enabled":true,"templateType":"general"}),
            "provider_not_found",
        ),
    ] {
        assert_eq!(
            gui.call("gui/usage/save", params)["error"]["message"],
            error
        );
    }
    let custom = gui.ok(
        "gui/usage/save",
        json!({"providerId":"one","enabled":true,"templateType":"custom","code":"({request:{url:''},extractor:function(r){return {remaining:1};}})","clearApiKey":true}),
    );
    assert_eq!(custom["config"]["hasApiKey"], false);
    assert!(custom["config"]["code"]
        .as_str()
        .unwrap()
        .contains("extractor"));
}

#[test]
fn gui_usage_plan_credentials_follow_the_provider_address() {
    let mut gui = Gui::new();
    gui.start();
    let mut volc = save("volc");
    volc["baseUrl"] = json!("https://ark.cn-beijing.volces.com/api/coding/v3");
    gui.ok("gui/provider/save", volc);
    let mut zhipu = save("zhipu");
    zhipu["baseUrl"] = json!("https://open.bigmodel.cn/api/paas/v4");
    gui.ok("gui/provider/save", zhipu);
    assert_eq!(
        gui.ok("gui/usage/get", json!({"providerId":"volc"}))["planProvider"],
        "volcengine"
    );
    let saved = gui.ok(
        "gui/usage/save",
        json!({"providerId":"volc","enabled":true,"templateType":"token_plan",
            "accessKeyId":"synthetic-secret-ak","secretAccessKey":"synthetic-secret-sk"}),
    );
    assert_eq!(saved["config"]["hasAccessKey"], true);
    let row = |gui: &Gui, id: &str| {
        gui.ok("gui/provider/list", json!({}))["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(row(&gui, "volc")["usageEnabled"], true);
    assert_eq!(row(&gui, "zhipu")["usageEnabled"], false);
    let cleared = gui.ok(
        "gui/usage/save",
        json!({"providerId":"volc","enabled":false,"templateType":"token_plan","clearAccessKey":true}),
    );
    assert_eq!(cleared["config"]["hasAccessKey"], false);
    assert_eq!(row(&gui, "volc")["usageEnabled"], false);

    let team = gui.ok(
        "gui/usage/save",
        json!({"providerId":"zhipu","enabled":true,"templateType":"token_plan","zhipuTeam":true,
            "teamOrganizationId":"org-1","teamProjectId":""}),
    );
    assert_eq!(team["planProvider"], "zhipu");
    assert_eq!(team["config"]["zhipuTeam"], true);
    assert_eq!(team["config"]["teamOrganizationId"], "org-1");
    // The team route is taken and reports the missing project ID without any network call.
    let result = gui.ok("gui/usage/query", json!({"providerId":"zhipu"}));
    assert_eq!(result["success"], false, "{result}");
    assert!(
        result["error"].as_str().unwrap().contains("project ID"),
        "{result}"
    );
    // The team choice applies only to Zhipu addresses.
    let personal = gui.ok(
        "gui/usage/save",
        json!({"providerId":"volc","enabled":true,"templateType":"token_plan","zhipuTeam":true}),
    );
    assert_eq!(personal["config"]["zhipuTeam"], false);
}

#[test]
fn gui_reorder_persists_full_order_without_changing_versions_and_refuses_stale_lists() {
    let mut gui = Gui::new();
    gui.start();
    assert!(gui.ok("status", json!({}))["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("providerOrdering")));
    for id in ["one", "two", "three"] {
        gui.ok("gui/provider/save", save(id));
    }
    let rows = |gui: &Gui| {
        gui.ok("gui/provider/list", json!({}))["providers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["id"].as_str().unwrap().to_string(),
                    row["version"].clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let before = rows(&gui);
    // Unordered rows list by id until the first reorder assigns every position.
    assert_eq!(
        before.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["one", "three", "two"]
    );
    let order = json!(["three", "one", "two"]);
    assert_eq!(
        gui.ok("gui/provider/reorder", json!({"providerIds":order}))["providerIds"],
        order
    );
    let after = rows(&gui);
    assert_eq!(
        after.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["three", "one", "two"]
    );
    for (id, version) in &before {
        assert_eq!(
            &after.iter().find(|(other, _)| other == id).unwrap().1,
            version,
            "a position change must not invalidate an open edit"
        );
    }
    let one = gui.ok("gui/provider/get", json!({"providerId":"one"}));
    gui.ok(
        "gui/provider/copy",
        json!({"providerId":"one","expectedVersion":one["version"],"newId":"four","name":"Four"}),
    );
    assert_eq!(rows(&gui).last().unwrap().0, "four");
    for stale in [
        json!(["three", "one", "two"]),
        json!(["three", "one", "two", "two"]),
        json!(["three", "one", "two", "missing"]),
    ] {
        assert_eq!(
            gui.call("gui/provider/reorder", json!({"providerIds":stale}))["error"]["message"],
            "version_conflict"
        );
    }
    assert_eq!(
        gui.call("gui/provider/reorder", json!({"providerIds":["../bad"]}))["error"]["message"],
        "invalid_params"
    );
    assert_eq!(
        rows(&gui)
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        ["three", "one", "two", "four"]
    );
}

#[test]
fn gui_routed_switches_capture_live_tools_before_backup_restore_and_restart() {
    let mut gui = Gui::new();
    gui.start();
    gui.ok("gui/provider/save", save("direct"));
    for id in ["route-a", "route-b"] {
        let mut edit = save(id);
        edit["kind"] = json!("chat_completions");
        gui.ok("gui/provider/save", edit);
    }
    let path = gui.root.path().join("codex/config.toml");
    let tools = "\n[plugins.audit]\nenabled=false\n[[skills.config]]\npath='audit/SKILL.md'\nenabled=false\n";
    std::fs::write(&path, gui.config() + tools).unwrap();
    switch_gui(&gui, "route-a", "route-initial");
    std::fs::write(
        &path,
        gui.config()
            .replace("enabled = false", "enabled = true")
            .replace("enabled=false", "enabled=true"),
    )
    .unwrap();
    switch_gui(&gui, "route-b", "route-hot");
    let state: toml::Value = toml::from_str(&gui.config()).unwrap();
    assert_eq!(state["plugins"]["audit"]["enabled"].as_bool(), Some(true));
    assert_eq!(
        state["skills"]["config"][0]["enabled"].as_bool(),
        Some(true)
    );
    gui.stop();
    gui.start();
    switch_gui(&gui, "direct", "restored-direct");
    let state: toml::Value = toml::from_str(&gui.config()).unwrap();
    assert_eq!(state["plugins"]["audit"]["enabled"].as_bool(), Some(true));
    assert_eq!(
        state["skills"]["config"][0]["enabled"].as_bool(),
        Some(true)
    );
    assert!(!gui.config().contains("127.0.0.1"));
    switch_gui(&gui, "route-a", "route-delete");
    let mut state = gui.config().parse::<toml_edit::DocumentMut>().unwrap();
    state.remove("plugins");
    state.remove("skills");
    std::fs::write(&path, state.to_string()).unwrap();
    switch_gui(&gui, "route-b", "route-deleted-hot");
    gui.stop();
    gui.start();
    switch_gui(&gui, "direct", "deleted-direct");
    let state: toml::Value = toml::from_str(&gui.config()).unwrap();
    assert!(state.get("plugins").is_none());
    assert!(state.get("skills").is_none());
    switch_gui(&gui, "route-a", "deleted-route");
    let state: toml::Value = toml::from_str(&gui.config()).unwrap();
    assert!(state.get("plugins").is_none());
    assert!(state.get("skills").is_none());
    // Route state belongs to the client contract, never to provider rows.
    let db = rusqlite::Connection::open(gui.root.path().join("store/cc-switch.db")).unwrap();
    let mut rows = db
        .prepare("SELECT settings_config FROM providers WHERE app_type='codex'")
        .unwrap();
    for settings in rows.query_map([], |row| row.get::<_, String>(0)).unwrap() {
        let settings = settings.unwrap();
        for forbidden in ["127.0.0.1", "PROXY_MANAGED", "x-mycodex-route-token"] {
            assert!(
                !settings.contains(forbidden),
                "{forbidden} in a provider row"
            );
        }
    }
}

#[test]
fn chatgpt_catalog_repair_on_apply_preserves_live_auth_and_stops_discovery() {
    let mut gui = Gui::new();
    external_account(&gui, "alice", "team", "model-a");
    gui.start();
    let listed = gui.ok("gui/provider/list", json!({}));
    let id = listed["currentProviderId"].as_str().unwrap();
    let auth = std::fs::read(gui.root.path().join("codex/auth.json")).unwrap();
    // Seed the legacy shape an older host left: a catalog on the account row and
    // the generated catalog pointer in the live file.
    gui.stop();
    let db = rusqlite::Connection::open(gui.root.path().join("store/cc-switch.db")).unwrap();
    db.execute(
        "UPDATE providers SET settings_config=?1 WHERE id=?2 AND app_type='codex'",
        rusqlite::params![
            json!({"auth":{},"config":"model='model-a'\n",
                "modelCatalog":{"models":[{"model":"wrong-model"}]}})
            .to_string(),
            id
        ],
    )
    .unwrap();
    drop(db);
    let catalog = gui.root.path().join("codex/cc-switch-model-catalog.json");
    std::fs::write(&catalog, "{\"models\":[]}").unwrap();
    std::fs::write(
        gui.root.path().join("codex/config.toml"),
        format!(
            "{}model_catalog_json = {}\n",
            gui.config(),
            toml::Value::String(catalog.to_string_lossy().into_owned())
        ),
    )
    .unwrap();
    gui.start();
    assert!(gui.config().contains("model_catalog_json"));
    let before = gui.config();
    gui.ok("gui/provider/list", json!({}));
    assert_eq!(gui.config(), before, "Reading must not rewrite live files");
    let rejected = gui.call("gui/model/fetch", json!({"kind":"chatgpt"}));
    assert_eq!(rejected["error"]["message"], "invalid_params");
    switch_gui(&gui, id, "repair");
    assert!(!gui.config().contains("model_catalog_json"));
    let after_auth: Value =
        serde_json::from_slice(&std::fs::read(gui.root.path().join("codex/auth.json")).unwrap())
            .unwrap();
    assert_eq!(
        after_auth["tokens"],
        serde_json::from_slice::<Value>(&auth).unwrap()["tokens"]
    );
    let repaired = gui.ok("gui/provider/get", json!({"providerId":id}));
    assert_eq!(repaired["models"], json!([]));
    assert_eq!(repaired["model"], "model-a");
    gui.stop();
    gui.start();
    assert!(!gui.config().contains("model_catalog_json"));
}

#[test]
fn toml_provider_drafts_roundtrip_without_writing_until_save() {
    let mut gui = Gui::new();
    gui.start();
    let mut params = save("draft");
    params["kind"] = json!("chat_completions");
    params["commonConfigEnabled"] = json!(false);
    let saved = gui.ok("gui/provider/save", params.clone());
    params["expectedVersion"] = saved["version"].clone();
    let before = gui.config();
    let preview = gui.ok("gui/config/provider/preview", params.clone());
    let raw = preview["text"].as_str().unwrap();
    assert!(raw.contains("synthetic-secret-header"));
    assert!(!raw.contains("127.0.0.1"));
    let raw = raw
        .replace("model-a", "model-edited")
        .replace("https://example.invalid/v1", "https://edited.invalid/v1")
        .replace("synthetic-secret-header", "synthetic-secret-edited");
    params["editedText"] = json!(format!(
        "# keep comment\nmodel_context_window = 1000000\ncustom_preference = 'retained'\n{raw}"
    ));
    let edited = gui.ok("gui/config/provider/preview", params.clone());
    assert_eq!(edited["model"], "model-edited");
    assert_eq!(edited["baseUrl"], "https://edited.invalid/v1");
    assert_eq!(edited["advanced"]["modelContextWindow"], 1000000);
    assert_eq!(gui.config(), before);
    let unchanged = gui.ok("gui/provider/get", json!({"providerId":"draft"}));
    assert_eq!(unchanged["version"], saved["version"]);
    params["configToml"] = edited["text"].clone();
    params["model"] = edited["model"].clone();
    params["baseUrl"] = edited["baseUrl"].clone();
    params["advanced"] = edited["advanced"].clone();
    params.as_object_mut().unwrap().remove("editedText");
    let final_row = gui.ok("gui/provider/save", params.clone());
    params["expectedVersion"] = final_row["version"].clone();
    let reopened = gui.ok("gui/config/provider/preview", params.clone());
    assert!(reopened["text"]
        .as_str()
        .unwrap()
        .contains("synthetic-secret-edited"));
    assert!(reopened["text"]
        .as_str()
        .unwrap()
        .contains("# keep comment"));
    assert!(reopened["text"]
        .as_str()
        .unwrap()
        .contains("custom_preference"));
    for raw in [
        "bad = [synthetic-secret",
        "model_provider = 3",
        "[model_providers]\ncustom=3",
    ] {
        params["editedText"] = json!(raw);
        assert_eq!(
            gui.call("gui/config/provider/preview", params.clone())["error"]["message"],
            "invalid_config"
        );
    }
    let mut blank = save("new-draft");
    blank["name"] = json!("");
    blank["model"] = json!("");
    blank["baseUrl"] = json!("");
    gui.ok("gui/config/provider/preview", blank);
    assert_eq!(
        gui.ok("gui/provider/list", json!({}))["providers"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

fn with(params: &Value, extra: Value) -> Value {
    let mut params = params.clone();
    for (key, value) in extra.as_object().unwrap() {
        params[key] = value.clone();
    }
    params
}

fn rewrite_config(gui: &Gui, from: &str, to: &str) {
    let path = gui.root.path().join("codex/config.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains(from), "{from} missing from {text}");
    std::fs::write(path, text.replace(from, to)).unwrap();
}

#[test]
fn full_config_editor_writes_only_changed_global_settings() {
    let mut gui = Gui::new();
    gui.start();
    let params = save("editor");
    let saved = gui.ok("gui/provider/save", params.clone());
    let params = with(&params, json!({"expectedVersion":saved["version"]}));
    // MyCodex options and the user's own settings live only in config.toml.
    let path = gui.root.path().join("codex/config.toml");
    std::fs::write(
        &path,
        format!(
            "model_reasoning_summary = \"auto\"\napproval_policy = \"on-request\"\nsandbox_mode = \"read-only\"\n{}",
            gui.config()
        ),
    )
    .unwrap();
    let view = gui.ok("gui/config/provider/view", params.clone());
    let base = view["text"].as_str().unwrap().to_string();
    assert!(
        base.contains("model_reasoning_summary = \"auto\""),
        "{base}"
    );
    assert!(base.contains("model = \"model-a\""));
    assert!(base.contains("[model_providers.custom]"));
    let text = base
        .replace(
            "approval_policy = \"on-request\"",
            "approval_policy = \"never\"",
        )
        .replace("model = \"model-a\"", "model = \"model-b\"");
    let preview = gui.ok(
        "gui/config/provider/preview",
        with(&params, json!({"editorBase":base,"editedText":text})),
    );
    assert_eq!(preview["model"], "model-b");
    assert_eq!(preview["globalChanges"], json!(["approval_policy"]));
    let row = preview["text"].as_str().unwrap();
    assert!(!row.contains("approval_policy") && !row.contains("model_reasoning_summary"));
    // MyCodex options change a setting the editor left alone while it is open.
    rewrite_config(
        &gui,
        "model_reasoning_summary = \"auto\"",
        "model_reasoning_summary = \"detailed\"",
    );
    let saved = gui.ok(
        "gui/provider/save",
        with(
            &params,
            json!({"configToml":preview["text"],"model":"model-b","editor":{"base":base,"text":text}}),
        ),
    );
    assert!(saved.get("editorConflict").is_none(), "{saved}");
    assert_eq!(saved["globalApplied"], true);
    let config = gui.config();
    assert!(
        config.contains("model_reasoning_summary = \"detailed\""),
        "{config}"
    );
    assert!(config.contains("approval_policy = \"never\""));
    assert!(config.contains("sandbox_mode = \"read-only\""));
    assert!(config.contains("model = \"model-b\""));

    // The same key changed in the editor and outside it: nothing is written until the user chooses.
    let params = with(
        &params,
        json!({"expectedVersion":saved["version"],"model":"model-b","configToml":preview["text"]}),
    );
    let base = gui.ok("gui/config/provider/view", params.clone())["text"]
        .as_str()
        .unwrap()
        .to_string();
    let text = base
        .replace(
            "sandbox_mode = \"read-only\"",
            "sandbox_mode = \"workspace-write\"",
        )
        .replace(
            "approval_policy = \"never\"",
            "approval_policy = \"untrusted\"",
        );
    rewrite_config(
        &gui,
        "sandbox_mode = \"read-only\"",
        "sandbox_mode = \"danger-full-access\"",
    );
    let before = gui.config();
    let editor = |policy: &str| {
        with(
            &params,
            json!({"editor":{"base":base,"text":text,"onConflict":policy}}),
        )
    };
    let refused = gui.ok("gui/provider/save", editor("refuse"));
    assert_eq!(refused["editorConflict"]["keys"], json!(["sandbox_mode"]));
    assert_eq!(gui.config(), before, "a refused conflict writes nothing");
    let theirs = gui.ok("gui/provider/save", editor("keepTheirs"));
    assert!(theirs.get("editorConflict").is_none(), "{theirs}");
    let config = gui.config();
    assert!(
        config.contains("sandbox_mode = \"danger-full-access\""),
        "{config}"
    );
    assert!(config.contains("approval_policy = \"untrusted\""));
    let params = with(&params, json!({"expectedVersion":theirs["version"]}));
    let mine = gui.ok(
        "gui/provider/save",
        with(
            &params,
            json!({"editor":{"base":base,"text":text,"onConflict":"keepMine"}}),
        ),
    );
    assert!(mine.get("editorConflict").is_none(), "{mine}");
    assert!(gui.config().contains("sandbox_mode = \"workspace-write\""));

    // A form-only save never carries global edits.
    let params = with(
        &params,
        json!({"expectedVersion":mine["version"],"name":"renamed"}),
    );
    rewrite_config(
        &gui,
        "approval_policy = \"untrusted\"",
        "approval_policy = \"on-failure\"",
    );
    let renamed = gui.ok("gui/provider/save", params);
    assert!(renamed.get("editorConflict").is_none());
    assert!(gui.config().contains("approval_policy = \"on-failure\""));
}

#[test]
fn full_config_editor_keeps_routes_and_inactive_additions_off_live() {
    let mut gui = Gui::new();
    gui.start();
    let mut routed = save("routed");
    routed["kind"] = json!("chat_completions");
    let saved = gui.ok("gui/provider/save", routed.clone());
    let routed = with(&routed, json!({"expectedVersion":saved["version"]}));
    assert!(gui.config().contains("127.0.0.1"));
    let path = gui.root.path().join("codex/config.toml");
    std::fs::write(
        &path,
        format!("approval_policy = \"on-request\"\n{}", gui.config()),
    )
    .unwrap();
    let base = gui.ok("gui/config/provider/view", routed.clone())["text"]
        .as_str()
        .unwrap()
        .to_string();
    let text = base.replace(
        "approval_policy = \"on-request\"",
        "approval_policy = \"never\"",
    );
    let saved = gui.ok(
        "gui/provider/save",
        with(&routed, json!({"editor":{"base":base,"text":text}})),
    );
    assert!(saved.get("editorConflict").is_none(), "{saved}");
    let config = gui.config();
    assert!(config.contains("approval_policy = \"never\""), "{config}");
    assert!(
        config.contains("127.0.0.1"),
        "the route stays in place: {config}"
    );
    assert_eq!(
        gui.ok("status", json!({}))["route"]["running"],
        true,
        "editing the routed provider keeps routing"
    );

    // A new provider that does not become current only contributes global edits.
    let added = save("added");
    let base = gui.ok("gui/config/provider/view", added.clone())["text"]
        .as_str()
        .unwrap()
        .to_string();
    let text = base.replace(
        "approval_policy = \"never\"",
        "approval_policy = \"untrusted\"",
    );
    let saved = gui.ok(
        "gui/provider/save",
        with(&added, json!({"editor":{"base":base,"text":text}})),
    );
    assert!(saved.get("editorConflict").is_none(), "{saved}");
    let config = gui.config();
    assert!(
        config.contains("approval_policy = \"untrusted\""),
        "{config}"
    );
    assert!(
        config.contains("127.0.0.1"),
        "adding does not switch: {config}"
    );
    assert_eq!(
        gui.ok("gui/provider/list", json!({}))["currentProviderId"],
        "routed"
    );
}

#[test]
fn provider_editor_shows_the_rows_own_toml_and_leaves_global_settings_in_live() {
    let mut gui = Gui::new();
    external_account(&gui, "editor", "team", "model-a");
    gui.start();
    let list = gui.ok("gui/provider/list", json!({}));
    let row = &list["providers"][0];
    let preview = gui.ok(
        "gui/config/provider/preview",
        json!({
            "id": row["id"], "expectedVersion":row["version"], "name":"Named account",
            "kind":"chatgpt", "model":row["model"], "accountId":row["accountId"],
            "advanced":row["advanced"]
        }),
    );
    let config: toml::Value = preview["text"].as_str().unwrap().parse().unwrap();
    assert_eq!(config["model"].as_str(), Some("model-a"));
    assert!(
        config.get("model_reasoning_summary").is_none(),
        "Global settings stay in the live file, not in the provider row"
    );
    assert!(gui.config().contains("model_reasoning_summary"));
}

#[test]
fn known_chatgpt_variants_do_not_trigger_another_auto_capture() {
    for with_copy in [false, true] {
        let mut gui = Gui::new();
        external_account(&gui, "existing", "team", "model-a");
        gui.start();
        let list = gui.ok("gui/provider/list", json!({}));
        let row = &list["providers"][0];
        if with_copy {
            gui.ok(
                "gui/provider/copy",
                json!({"providerId":row["id"],"expectedVersion":row["version"],
        "newId":"manual-copy","name":"Manual variant"}),
            );
        }
        external_account(&gui, "other", "team", "other-model");
        gui.ok("gui/provider/list", json!({}));
        let live = external_account(&gui, "existing", "team", "externally-changed-model");
        let refreshed = gui.ok("gui/provider/list", json!({}));
        assert_eq!(
        refreshed["providers"].as_array().unwrap().len(),
        if with_copy { 3 } else { 2 },
        "An already-known account with ambiguous provider variants must not create another card"
    );
        assert_eq!(refreshed["liveState"], "current");
        assert!(
            refreshed["currentProviderId"] == row["id"]
                || refreshed["currentProviderId"] == "manual-copy"
        );
        assert_live_unchanged(&gui, &live);
        let again = gui.ok("gui/provider/list", json!({}));
        assert_eq!(again["currentProviderId"], refreshed["currentProviderId"]);
        assert_eq!(
            again["providers"].as_array().unwrap().len(),
            if with_copy { 3 } else { 2 }
        );
    }
}

#[test]
fn ignored_legacy_fields_do_not_break_exact_provider_matching() {
    let mut gui = Gui::new();
    external_account(&gui, "legacy-match", "team", "model-a");
    gui.start();
    let before = gui.ok("gui/provider/list", json!({}));
    std::fs::write(
        gui.root.path().join("codex/config.toml"),
        format!("disable_response_storage=true\n{}", gui.config()),
    )
    .unwrap();
    let after = gui.ok("gui/provider/list", json!({}));
    assert_eq!(after["currentProviderId"], before["currentProviderId"]);
    assert_eq!(after["providers"].as_array().unwrap().len(), 1);
    let diagnostics =
        std::fs::read_to_string(gui.root.path().join("store/auto-capture.jsonl")).unwrap();
    let last: Value = serde_json::from_str(diagnostics.lines().last().unwrap()).unwrap();
    assert_eq!(last["capture"]["exactCount"], 1);
    assert_eq!(last["capture"]["branch"], "exact_previous");
}

#[test]
fn native_cc_edit_of_single_chatgpt_card_keeps_existing_provider() {
    for use_other_current in [false, true] {
        let mut gui = Gui::new();
        external_account(&gui, "single-account", "team", "model-a");
        gui.start();
        let list = gui.ok("gui/provider/list", json!({}));
        let row = &list["providers"][0];
        gui.ok(
            "gui/provider/save",
            json!({"id":row["id"],"expectedVersion":row["version"],
            "name":"Manual account", "kind":"chatgpt", "model":"model-a",
            "accountId":row["accountId"], "commonConfigEnabled":true}),
        );
        if use_other_current {
            external_account(&gui, "other", "team", "other-model");
            gui.ok("gui/provider/list", json!({}));
        }
        external_account(&gui, "single-account", "team", "model-a");
        let config = gui.config();
        let path = gui.root.path().join("codex/config.toml");
        for enabled in [true, false] {
            std::fs::write(&path, if enabled {
                format!("{config}model_context_window=1000000\nmodel_auto_compact_token_limit=900000\n")
            } else { config.clone() }).unwrap();
            let expected = gui.config();
            let captured = gui.ok("gui/provider/list", json!({}));
            assert_eq!(
                captured["providers"].as_array().unwrap().len(),
                if use_other_current { 2 } else { 1 }
            );
            assert_eq!(captured["currentProviderId"], row["id"]);
            let current = captured["providers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["id"] == row["id"])
                .unwrap();
            assert_eq!(current["name"], "Manual account");
            assert_eq!(gui.config(), expected);
        }
    }
}

#[test]
fn capture_diagnostics_record_decisions_and_partial_failure_without_private_data() {
    let mut gui = Gui::new();
    external_account(
        &gui,
        "diagnostic-private-person",
        "diagnostic-private-team",
        "private-model",
    );
    gui.start();
    let initial = gui.ok("gui/provider/list", json!({}));
    let id = initial["currentProviderId"].as_str().unwrap();
    let path = gui.root.path().join("store/auto-capture.jsonl");
    let records = || -> Vec<Value> {
        let text = std::fs::read_to_string(&path).unwrap();
        for private in [
            "synthetic-secret",
            "diagnostic-private",
            "example.invalid",
            "private-model",
            id,
        ] {
            assert!(!text.contains(private), "Diagnostic leaked private input");
        }
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    };
    let first = records();
    let created = first.iter().find(|v| v["action"] == "created").unwrap();
    assert_eq!(created["capture"]["branch"], "new_identity");
    assert_eq!(created["capture"]["candidateCount"], 0);
    assert_eq!(created["capture"]["providerSaved"], true);
    assert_eq!(created["capture"]["accountImported"], true);
    assert_eq!(created["capture"]["stage"], "complete");
    assert_eq!(
        created["capture"]["providerRef"].as_str().unwrap().len(),
        64
    );
    assert_eq!(first.last().unwrap()["action"], "reused");
    external_account(
        &gui,
        "diagnostic-private-person",
        "diagnostic-private-team",
        "changed-private-model",
    );
    gui.ok("gui/provider/list", json!({}));
    let reused = records().pop().unwrap();
    assert_eq!(reused["capture"]["branch"], "identity_previous");
    assert_eq!(reused["capture"]["candidateCount"], 1);
    assert_eq!(reused["capture"]["exactCount"], 0);
    assert_eq!(
        reused["capture"]["providerRef"],
        created["capture"]["providerRef"]
    );
    assert_eq!(reused["capture"]["providerSaved"], false);
    let db = rusqlite::Connection::open(gui.root.path().join("store/cc-switch.db")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_capture_diagnostic BEFORE INSERT ON providers BEGIN SELECT RAISE(FAIL, 'synthetic-secret-failure'); END;").unwrap();
    external_account(
        &gui,
        "diagnostic-private-other",
        "diagnostic-private-team",
        "private-model",
    );
    let failed = gui.ok("gui/provider/list", json!({}));
    assert_eq!(failed["liveState"], "unavailable");
    let failure = records().pop().unwrap();
    assert_eq!(failure["action"], "failed");
    assert_eq!(failure["capture"]["stage"], "save_provider");
    assert_eq!(failure["capture"]["accountImported"], true);
    assert_eq!(failure["capture"]["providerSaved"], false);
    assert_eq!(failure["capture"]["currentSet"], false);
    assert!(failure["error"].is_string());
    db.execute_batch("DROP TRIGGER fail_capture_diagnostic;")
        .unwrap();
    gui.stop();
    gui.start();
    assert!(records().len() > first.len());
    assert!(records().iter().any(|v| v["action"] == "failed"));
    // A broken log destination must not block or roll back capture.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    external_account(
        &gui,
        "diagnostic-private-new",
        "diagnostic-private-team",
        "private-model",
    );
    let result = gui.ok("gui/provider/list", json!({}));
    assert_eq!(result["liveState"], "current");
    assert_eq!(result["providers"].as_array().unwrap().len(), 3);
}

fn session_fixture(gui: &Gui, id: &str, provider: &str) -> std::path::PathBuf {
    let dir = gui.root.path().join("codex/sessions/2026/10/10");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("rollout-2026-10-10T00-00-00-{id}.jsonl"));
    let meta = json!({"type":"session_meta","payload":{"id":id,"model_provider":provider}});
    let turn = json!({"type":"response_item","payload":{"type":"message","content":"kept"}});
    std::fs::write(&path, format!("{meta}\n{turn}\n")).unwrap();
    path
}

fn session_provider(path: &std::path::Path) -> String {
    let text = std::fs::read_to_string(path).unwrap();
    let meta: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    meta["payload"]["model_provider"]
        .as_str()
        .unwrap()
        .to_string()
}

fn thread_providers(gui: &Gui) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open(gui.root.path().join("codex/state_5.sqlite")).unwrap();
    let mut statement = conn
        .prepare("SELECT id, model_provider FROM threads ORDER BY id")
        .unwrap();
    let rows = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap();
    rows.map(Result::unwrap).collect()
}

#[test]
fn unified_session_history_resumes_relay_sessions_with_the_chatgpt_account() {
    let mut gui = Gui::new();
    external_account(&gui, "alice", "team-workspace", "model-a");
    gui.start();
    let account = gui.ok("gui/provider/list", json!({}))["currentProviderId"]
        .as_str()
        .unwrap()
        .to_string();
    gui.ok("gui/provider/save", save("api"));
    assert!(gui.ok("status", json!({}))["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("unifiedSessionHistory")));
    let initial = gui.ok("gui/sessionHistory/get", json!({}));
    assert_eq!(initial["unified"], false, "{initial}");
    assert_eq!(initial["pending"], false, "{initial}");

    let enabled = gui.ok("gui/sessionHistory/set", json!({"unified":true}));
    assert_eq!(enabled["unified"], true, "{enabled}");
    assert_eq!(enabled["globalApplied"], true, "{enabled}");
    assert_eq!(enabled["moved"]["sessions"], 0, "{enabled}");
    let auth = std::fs::read(gui.root.path().join("codex/auth.json")).unwrap();
    // The account now runs under the shared id, still with its own login.
    let config: toml::Value = gui.config().parse().unwrap();
    assert_eq!(
        config["model_provider"].as_str(),
        Some("custom"),
        "{config}"
    );
    let mirror = &config["model_providers"]["custom"];
    assert_eq!(
        mirror["requires_openai_auth"].as_bool(),
        Some(true),
        "{config}"
    );
    assert!(mirror.get("base_url").is_none(), "{config}");
    assert!(
        mirror.get("experimental_bearer_token").is_none(),
        "{config}"
    );
    let list = gui.ok("gui/provider/list", json!({}));
    assert_eq!(list["currentProviderId"], account.as_str(), "{list}");
    assert_eq!(list["providers"].as_array().unwrap().len(), 2, "{list}");

    // Relay and account keep the same session id across switches.
    switch_gui(&gui, "api", "to-api");
    let config: toml::Value = gui.config().parse().unwrap();
    assert_eq!(config["model_provider"].as_str(), Some("custom"));
    assert_eq!(
        config["model_providers"]["custom"]["base_url"].as_str(),
        Some("https://example.invalid/v1")
    );
    switch_gui(&gui, &account, "to-account");
    let config: toml::Value = gui.config().parse().unwrap();
    assert_eq!(
        config["model_provider"].as_str(),
        Some("custom"),
        "{config}"
    );
    assert!(config["model_providers"]["custom"]
        .get("base_url")
        .is_none());
    assert_eq!(
        std::fs::read(gui.root.path().join("codex/auth.json")).unwrap(),
        auth
    );
    // The shared id lives only in the live file, never in the account's saved row.
    let row: String = rusqlite::Connection::open(gui.root.path().join("store/cc-switch.db"))
        .unwrap()
        .query_row(
            "SELECT settings_config FROM providers WHERE id = ?1 AND app_type = 'codex'",
            [&account],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!row.contains("requires_openai_auth"), "{row}");
    let list = gui.ok("gui/provider/list", json!({}));
    assert_eq!(list["currentProviderId"], account.as_str(), "{list}");
    assert_eq!(list["providers"].as_array().unwrap().len(), 2, "{list}");

    // A restart keeps the setting.
    gui.stop();
    gui.start();
    assert_eq!(gui.ok("gui/sessionHistory/get", json!({}))["unified"], true);

    let disabled = gui.ok("gui/sessionHistory/set", json!({"unified":false}));
    assert_eq!(disabled["unified"], false, "{disabled}");
    assert_eq!(disabled["globalApplied"], true, "{disabled}");
    let config: toml::Value = gui.config().parse().unwrap();
    assert!(config.get("model_provider").is_none(), "{config}");
    assert_eq!(
        gui.ok("gui/provider/list", json!({}))["currentProviderId"],
        account.as_str()
    );
}

#[test]
fn unified_session_history_changes_no_live_file_while_a_relay_is_in_use() {
    let mut gui = Gui::new();
    external_account(&gui, "alice", "team-workspace", "model-a");
    gui.start();
    gui.ok("gui/provider/save", save("api"));
    switch_gui(&gui, "api", "to-api");
    let before = gui.config();
    let enabled = gui.ok("gui/sessionHistory/set", json!({"unified":true}));
    assert_eq!(enabled["globalApplied"], false, "{enabled}");
    assert_eq!(gui.config(), before);
    assert!(enabled["moved"]["error"].is_null(), "{enabled}");
    assert_eq!(
        gui.call("gui/sessionHistory/set", json!({"unified":"yes"}))["error"]["message"],
        "invalid_params"
    );
}

#[test]
fn unified_session_history_moves_official_sessions_both_ways_without_copying_them() {
    let mut gui = Gui::new();
    external_account(&gui, "alice", "team-workspace", "model-a");
    let official = session_fixture(&gui, "11111111-1111-4111-8111-111111111111", "openai");
    let relay = session_fixture(&gui, "22222222-2222-4222-8222-222222222222", "custom");
    let other = session_fixture(&gui, "33333333-3333-4333-8333-333333333333", "my-relay");
    let relay_before = std::fs::read(&relay).unwrap();
    {
        let conn =
            rusqlite::Connection::open(gui.root.path().join("codex/state_5.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, model_provider TEXT NOT NULL);
             INSERT INTO threads VALUES ('11111111-1111-4111-8111-111111111111','openai'),
                ('22222222-2222-4222-8222-222222222222','custom'),
                ('33333333-3333-4333-8333-333333333333','my-relay');",
        )
        .unwrap();
    }
    gui.start();
    let preview = gui.ok("gui/sessionHistory/preview", json!({}));
    assert_eq!(preview["toMigrate"], 1, "{preview}");
    assert_eq!(preview["toRestore"], 0, "{preview}");

    // Turning it on moves the earlier official sessions without being asked.
    let enabled = gui.ok("gui/sessionHistory/set", json!({"unified":true}));
    assert_eq!(enabled["moved"]["sessions"], 1, "{enabled}");
    assert_eq!(enabled["moved"]["indexRows"], 1, "{enabled}");
    assert!(enabled["moved"]["error"].is_null(), "{enabled}");
    assert_eq!(enabled["pending"], false, "{enabled}");
    assert_eq!(session_provider(&official), "custom");
    assert!(std::fs::read_to_string(&official).unwrap().contains("kept"));
    assert_eq!(std::fs::read(&relay).unwrap(), relay_before);
    assert_eq!(session_provider(&other), "my-relay");
    assert_eq!(
        thread_providers(&gui),
        vec![
            (
                "11111111-1111-4111-8111-111111111111".into(),
                "custom".into()
            ),
            (
                "22222222-2222-4222-8222-222222222222".into(),
                "custom".into()
            ),
            (
                "33333333-3333-4333-8333-333333333333".into(),
                "my-relay".into()
            ),
        ]
    );
    // Only the ids that were official are kept, in the private store.
    let store = gui.root.path().join("store");
    let ledger = std::fs::read_to_string(store.join("codex-session-history-ledger.json")).unwrap();
    assert!(
        ledger.contains("11111111-1111-4111-8111-111111111111"),
        "{ledger}"
    );
    assert!(!ledger.contains("22222222"), "{ledger}");
    assert!(!store
        .join("backups/codex-official-history-unify-v1")
        .exists());
    assert_eq!(
        gui.ok("gui/sessionHistory/set", json!({"unified":true}))["moved"]["sessions"],
        0
    );

    // A turn added while unified survives the move back.
    let mut text = std::fs::read_to_string(&official).unwrap();
    text.push_str(&format!(
        "{}\n",
        json!({"type":"response_item","payload":{"type":"message","content":"later turn"}})
    ));
    std::fs::write(&official, text).unwrap();
    let preview = gui.ok("gui/sessionHistory/preview", json!({}));
    assert_eq!(preview["toMigrate"], 0, "{preview}");
    assert_eq!(preview["toRestore"], 1, "{preview}");

    let disabled = gui.ok("gui/sessionHistory/set", json!({"unified":false}));
    assert_eq!(disabled["moved"]["sessions"], 1, "{disabled}");
    assert_eq!(disabled["moved"]["indexRows"], 1, "{disabled}");
    assert_eq!(disabled["pending"], false, "{disabled}");
    assert_eq!(session_provider(&official), "openai");
    let restored = std::fs::read_to_string(&official).unwrap();
    assert!(restored.contains("kept") && restored.contains("later turn"));
    assert_eq!(std::fs::read(&relay).unwrap(), relay_before);
    assert_eq!(
        thread_providers(&gui)[0],
        (
            "11111111-1111-4111-8111-111111111111".into(),
            "openai".into()
        )
    );

    // Going round again moves the same sessions and still copies nothing.
    let enabled = gui.ok("gui/sessionHistory/set", json!({"unified":true}));
    assert_eq!(enabled["moved"]["sessions"], 1, "{enabled}");
    let disabled = gui.ok("gui/sessionHistory/set", json!({"unified":false}));
    assert_eq!(disabled["moved"]["sessions"], 1, "{disabled}");
    assert_eq!(session_provider(&official), "openai");
    assert!(!store
        .join("backups/codex-official-history-unify-v1")
        .exists());
    assert!(!store
        .join("backups/codex-official-history-unify-restore-v1")
        .exists());
    assert_eq!(
        gui.ok("gui/sessionHistory/get", json!({}))["pending"],
        false
    );
}

fn mixed_session(gui: &Gui, id: &str) -> std::path::PathBuf {
    let dir = gui.root.path().join("codex/sessions/2026/10/10");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("rollout-2026-10-10T22-34-05-{id}.jsonl"));
    let lines = [
        json!({"type":"session_meta","payload":{"id":id,"model_provider":"custom"}}),
        json!({"type":"response_item","payload":{"type":"reasoning","id":"601f9c7c","summary":[],
            "content":[{"type":"reasoning_text","text":"plan"}],"encrypted_content":"9716bfa2-0"}}),
        json!({"type":"response_item","payload":{"type":"message","id":"09c974db","role":"assistant",
            "content":[{"type":"output_text","text":"kept"}]}}),
        json!({"type":"response_item","payload":{"type":"reasoning","id":"rs_1","summary":[],
            "encrypted_content":"gAAAAABqofficial"}}),
    ];
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(&path, text).unwrap();
    path
}

#[test]
fn session_repair_preserves_paginated_fork_boundaries_after_a_provider_switch() {
    let mut gui = Gui::new();
    external_account(&gui, "alice", "team-workspace", "model-a");
    let id = "01a1263c-44bd-7800-8000-000000000001";
    let session = mixed_session(&gui, id);
    let records = [
        json!({"type":"session_meta","payload":{"id":id,"model_provider":"custom"}}),
        json!({"type":"event_msg","payload":{"type":"task_started"}}),
        json!({"type":"response_item","payload":{"type":"reasoning","summary":[]}}),
        json!({"type":"event_msg","payload":{"type":"turn_aborted"}}),
        json!({"type":"event_msg","payload":{"type":"task_started"}}),
        json!({"type":"response_item","payload":{"type":"message","id":"09c974db","role":"assistant","content":"你好"}}),
        json!({"type":"event_msg","payload":{"type":"task_complete"}}),
    ];
    let mut original = String::new();
    for (ordinal, mut record) in records.into_iter().enumerate() {
        record["ordinal"] = json!(ordinal);
        original.push_str(&format!("{record}\n"));
    }
    std::fs::write(&session, &original).unwrap();
    let db =
        rusqlite::Connection::open(gui.root.path().join("codex/thread_history_1.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE thread_history_projection_state(thread_id TEXT PRIMARY KEY,
            next_rollout_ordinal INTEGER, next_rollout_byte_offset INTEGER);
         CREATE TABLE thread_turns(thread_id TEXT, rollout_ordinal INTEGER, rollout_byte_offset INTEGER,
            rollout_end_ordinal INTEGER, rollout_end_byte_offset INTEGER);
         INSERT INTO thread_history_projection_state VALUES ('other', 2, 50);",
    ).unwrap();
    let start = original.split_inclusive('\n').next().unwrap().len();
    let middle: usize = original.split_inclusive('\n').take(4).map(str::len).sum();
    db.execute(
        "INSERT INTO thread_history_projection_state VALUES (?1,7,?2)",
        rusqlite::params![id, original.len()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO thread_turns VALUES (?1,1,?2,3,?3), (?1,4,?3,6,?4)",
        rusqlite::params![id, start, middle, original.len()],
    )
    .unwrap();

    gui.start();
    gui.ok("gui/sessionHistory/set", json!({"unified":true}));
    let resume = json!({"threadId":id.to_ascii_uppercase(),"mode":"resume"});
    let locks = gui.root.path().join("codex/thread-writer-locks");
    std::fs::create_dir_all(&locks).unwrap();
    let writer = std::fs::File::create(locks.join(format!("{id}.lock"))).unwrap();
    writer.lock().unwrap();
    assert_eq!(
        gui.call("gui/sessionHistory/repair", resume.clone())["error"]["message"],
        "session_changed"
    );
    assert_eq!(std::fs::read_to_string(&session).unwrap(), original);
    drop(writer);

    // Fail the last update after the turn offsets have been written.
    db.execute_batch(
        "CREATE TRIGGER fail_cursor BEFORE UPDATE ON thread_history_projection_state
        BEGIN SELECT RAISE(ABORT, 'test'); END;",
    )
    .unwrap();
    assert!(gui
        .call("gui/sessionHistory/repair", resume.clone())
        .get("error")
        .is_some());
    assert_eq!(std::fs::read_to_string(&session).unwrap(), original);
    let saved: usize = db
        .query_row(
            "SELECT MAX(rollout_end_byte_offset) FROM thread_turns",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(saved, original.len());
    db.execute_batch("DROP TRIGGER fail_cursor").unwrap();

    let result = gui.ok("gui/sessionHistory/repair", resume.clone());
    assert_eq!(result["repaired"], true);
    let cleaned = std::fs::read_to_string(&session).unwrap();
    assert!(cleaned.contains("你好") && cleaned.len() < original.len());
    let boundary: usize = cleaned.split_inclusive('\n').take(3).map(str::len).sum();
    let cursor = |key| {
        db.query_row(
            "SELECT next_rollout_ordinal, next_rollout_byte_offset
             FROM thread_history_projection_state WHERE thread_id=?1",
            [key],
            |r| Ok((r.get::<_, usize>(0)?, r.get::<_, usize>(1)?)),
        )
        .unwrap()
    };
    assert_eq!(cursor(id), (7, cleaned.len()));
    assert_eq!(cursor("other"), (2, 50));
    let mut turns = db
        .prepare(
            "SELECT rollout_byte_offset, rollout_end_byte_offset
             FROM thread_turns WHERE thread_id=?1 ORDER BY rollout_ordinal",
        )
        .unwrap();
    let bounds: Vec<(usize, usize)> = turns
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(bounds, [(start, boundary), (boundary, cleaned.len())]);
    assert_eq!(
        gui.ok("gui/sessionHistory/repair", resume)["repaired"],
        false
    );
    assert_eq!(cursor(id), (7, cleaned.len()));
}

#[test]
fn session_repair_cleans_another_providers_turns_before_the_chatgpt_account_resumes_them() {
    let mut gui = Gui::new();
    external_account(&gui, "alice", "team-workspace", "model-a");
    let id = "01a1263c-44bd-7800-8000-000000000001";
    let session = mixed_session(&gui, id);
    let original = std::fs::read(&session).unwrap();
    gui.start();
    assert!(gui.ok("status", json!({}))["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("sessionHistoryRepair")));
    let resume = json!({"threadId":id,"mode":"resume"});
    assert_eq!(
        gui.ok("gui/sessionHistory/get", json!({}))["repairOnResume"],
        false
    );
    // Separate histories never mix providers, so nothing is touched.
    assert_eq!(
        gui.ok("gui/sessionHistory/repair", resume.clone())["skipped"],
        "not_unified"
    );
    assert_eq!(std::fs::read(&session).unwrap(), original);

    gui.ok("gui/sessionHistory/set", json!({"unified":true}));
    assert_eq!(
        gui.ok("gui/sessionHistory/get", json!({}))["repairOnResume"],
        true
    );
    let repaired = gui.ok("gui/sessionHistory/repair", resume.clone());
    assert_eq!(repaired["repaired"], true, "{repaired}");
    assert_eq!(repaired["reasoning"], 1, "{repaired}");
    assert_eq!(repaired["ids"], 1, "{repaired}");
    let text = std::fs::read_to_string(&session).unwrap();
    assert!(
        !text.contains("reasoning_text") && !text.contains("09c974db"),
        "{text}"
    );
    assert!(
        text.contains("kept") && text.contains("gAAAAABqofficial"),
        "{text}"
    );
    // The original stays in the private store, away from Codex's session list.
    let generations: Vec<_> = std::fs::read_dir(
        gui.root
            .path()
            .join("store/backups/codex-session-repair-v1"),
    )
    .unwrap()
    .map(|entry| entry.unwrap().path())
    .collect();
    assert_eq!(generations.len(), 1);
    assert_eq!(
        std::fs::read(generations[0].join(session.file_name().unwrap())).unwrap(),
        original
    );
    assert_eq!(
        gui.ok("gui/sessionHistory/repair", resume.clone())["skipped"],
        "nothing_to_repair"
    );

    // After a refusal every reasoning item goes, whoever issued it.
    let rejected = gui.ok(
        "gui/sessionHistory/repair",
        json!({"threadId":id,"mode":"rejected"}),
    );
    assert_eq!(rejected["reasoning"], 1, "{rejected}");
    assert!(!std::fs::read_to_string(&session)
        .unwrap()
        .contains("gAAAAABqofficial"));
    assert_eq!(
        gui.ok(
            "gui/sessionHistory/repair",
            json!({"threadId":"01a1263c-0000-7000-8000-000000000009","mode":"rejected"})
        )["skipped"],
        "not_found"
    );
    for params in [
        json!({"threadId":"../../auth","mode":"rejected"}),
        json!({"threadId":id,"mode":"everything"}),
        json!({"mode":"resume"}),
    ] {
        assert_eq!(
            gui.call("gui/sessionHistory/repair", params)["error"]["message"],
            "invalid_params"
        );
    }

    // A relay in use reads its own history; resuming leaves it alone.
    gui.ok("gui/provider/save", save("api"));
    switch_gui(&gui, "api", "repair-relay");
    assert_eq!(
        gui.ok("gui/sessionHistory/get", json!({}))["repairOnResume"],
        false
    );
    assert_eq!(
        gui.ok("gui/sessionHistory/repair", resume)["skipped"],
        "not_official"
    );
}

fn catalog_text(gui: &Gui) -> String {
    let config: toml::Value = gui.config().parse().unwrap();
    let catalog = config["model_catalog_json"].as_str().unwrap();
    std::fs::read_to_string(gui.root.path().join("codex").join(catalog))
        .or_else(|_| std::fs::read_to_string(catalog))
        .unwrap()
}

fn stack_member_ids(view: &Value) -> Vec<String> {
    view["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member["providerId"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn aggregation_publishes_listed_providers_and_returns_to_the_default() {
    let mut gui = Gui::new();
    gui.start();
    for id in ["relay-a", "relay-b"] {
        gui.ok("gui/provider/save", save(id));
    }
    let mut chat = save("relay-chat");
    chat["kind"] = json!("chat_completions");
    gui.ok("gui/provider/save", chat);
    switch_gui(&gui, "relay-a", "to-a");
    assert!(gui.ok("status", json!({}))["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("aggregation")));
    let idle = gui.ok("gui/stack/get", json!({}));
    assert_eq!(idle["active"], false, "{idle}");
    assert!(idle["providers"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["joinRefusal"].is_null()));

    let entered = gui.ok(
        "gui/stack/enter",
        json!({"defaultProviderId":"relay-a","memberIds":["relay-b","relay-chat"]}),
    );
    assert_eq!(entered["active"], true, "{entered}");
    assert_eq!(entered["globalApplied"], true);
    assert_eq!(entered["defaultProviderId"], "relay-a");
    assert_eq!(
        stack_member_ids(&entered),
        ["relay-b", "relay-chat", "relay-a"]
    );
    let config: toml::Value = gui.config().parse().unwrap();
    assert_eq!(config["model_provider"].as_str(), Some("custom"));
    let route = &config["model_providers"]["custom"];
    assert!(route["base_url"].as_str().unwrap().contains("127.0.0.1"));
    assert!(route["http_headers"].get("x-mycodex-route-token").is_some());
    let catalog = catalog_text(&gui);
    assert!(catalog.contains("ccs-relay-b/model-a"), "{catalog}");
    assert!(catalog.contains("ccs-relay-chat/model-a"), "{catalog}");
    let route_status = &gui.ok("status", json!({}))["route"];
    assert_eq!(route_status["stack"], true, "{route_status}");
    assert_eq!(route_status["accepting"], true, "{route_status}");

    let removed = gui.ok(
        "gui/stack/member/set",
        json!({"providerId":"relay-b","enabled":false}),
    );
    assert_eq!(removed["globalApplied"], true);
    assert!(!catalog_text(&gui).contains("ccs-relay-b/"));
    let refused = gui.call(
        "gui/stack/member/set",
        json!({"providerId":"relay-a","enabled":false}),
    );
    assert_eq!(
        refused["error"]["message"], "stack_default_cannot_be_removed",
        "{refused}"
    );

    // A model chosen from another provider never becomes the default's own.
    let path = gui.root.path().join("codex/config.toml");
    let mut doc: toml_edit::DocumentMut = gui.config().parse().unwrap();
    doc["model"] = toml_edit::value("ccs-relay-chat/model-a");
    std::fs::write(&path, doc.to_string()).unwrap();
    switch_gui(&gui, "relay-chat", "to-chat");
    let moved = gui.ok("gui/stack/get", json!({}));
    assert_eq!(moved["defaultProviderId"], "relay-chat", "{moved}");
    assert!(catalog_text(&gui).contains("ccs-relay-a/model-a"));

    // The default needs conversion, so leaving aggregation keeps the route.
    let left = gui.ok("gui/stack/exit", json!({}));
    assert_eq!(left["active"], false, "{left}");
    assert_eq!(stack_member_ids(&left), ["relay-chat", "relay-a"]);
    let route_status = &gui.ok("status", json!({}))["route"];
    assert_eq!(route_status["mode"], "proxy", "{route_status}");
    assert_eq!(route_status["stack"], false, "{route_status}");
    assert!(!catalog_text(&gui).contains("ccs-"));

    gui.ok("gui/stack/enter", json!({"defaultProviderId":"relay-a"}));
    gui.ok("gui/stack/exit", json!({}));
    let config: toml::Value = gui.config().parse().unwrap();
    assert!(!gui.config().contains("127.0.0.1"), "{config}");
    assert_eq!(config["model"].as_str(), Some("model-a"), "{config}");
    let list = gui.ok("gui/provider/list", json!({}));
    assert_eq!(list["currentProviderId"], "relay-a");
}

#[test]
fn aggregation_survives_a_restart_and_deleting_a_member() {
    let mut gui = Gui::new();
    gui.start();
    for id in ["relay-a", "relay-b"] {
        gui.ok("gui/provider/save", save(id));
    }
    switch_gui(&gui, "relay-a", "to-a");
    gui.ok(
        "gui/stack/enter",
        json!({"defaultProviderId":"relay-a","memberIds":["relay-b"]}),
    );
    gui.stop();
    gui.start();
    let view = gui.ok("gui/stack/get", json!({}));
    assert_eq!(view["active"], true, "{view}");
    assert_eq!(gui.ok("status", json!({}))["route"]["accepting"], true);
    let default = gui.ok("gui/provider/get", json!({"providerId":"relay-a"}));
    let refused = gui.call(
        "gui/provider/delete",
        json!({"providerId":"relay-a","expectedVersion":default["version"]}),
    );
    assert_eq!(refused["error"]["message"], "provider_in_use", "{refused}");
    let member = gui.ok("gui/provider/get", json!({"providerId":"relay-b"}));
    let target = gui.ok("gui/vault/list", json!({}))["target"].clone();
    let refused = gui.call(
        "gui/vault/removeLocal",
        json!({"target":target,"providerId":"relay-b","expectedVersion":member["version"]}),
    );
    assert_eq!(refused["error"]["message"], "provider_in_use");
    assert_eq!(stack_member_ids(&gui.ok("gui/stack/get", json!({}))).len(), 2);
    gui.ok(
        "gui/provider/delete",
        json!({"providerId":"relay-b","expectedVersion":member["version"]}),
    );
    assert_eq!(
        stack_member_ids(&gui.ok("gui/stack/get", json!({}))),
        ["relay-a"]
    );
    assert!(!catalog_text(&gui).contains("ccs-relay-b/"));
}

#[test]
fn aggregated_model_choices_survive_a_restart_while_still_published() {
    let mut gui = Gui::new();
    gui.start();
    for id in ["relay-a", "relay-b"] {
        gui.ok("gui/provider/save", save(id));
    }
    switch_gui(&gui, "relay-a", "to-a");
    let entered = gui.ok(
        "gui/stack/enter",
        json!({"defaultProviderId":"relay-a","memberIds":["relay-b"]}),
    );
    let chosen = entered["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|member| member["providerId"] == "relay-b")
        .and_then(|member| member["modelIds"][0].as_str())
        .unwrap()
        .to_string();
    let choose = |gui: &Gui| {
        let mut live: toml_edit::DocumentMut = gui.config().parse().unwrap();
        live["model"] = toml_edit::value(chosen.as_str());
        live["model_reasoning_effort"] = toml_edit::value("high");
        std::fs::write(gui.root.path().join("codex/config.toml"), live.to_string()).unwrap();
    };
    choose(&gui);
    gui.stop();
    gui.start();
    let live: toml::Value = gui.config().parse().unwrap();
    assert_eq!(live["model"].as_str(), Some(chosen.as_str()), "{live}");
    assert_eq!(
        live["model_reasoning_effort"].as_str(),
        Some("high"),
        "{live}"
    );
    assert_eq!(gui.ok("status", json!({}))["route"]["accepting"], true);

    // A model whose provider left the list falls back to the default's own.
    gui.ok(
        "gui/stack/member/set",
        json!({"providerId":"relay-b","enabled":false}),
    );
    choose(&gui);
    gui.stop();
    gui.start();
    let live: toml::Value = gui.config().parse().unwrap();
    assert_eq!(live["model"].as_str(), Some("model-a"), "{live}");
    assert_eq!(
        live["model_reasoning_effort"].as_str(),
        Some("high"),
        "{live}"
    );
    assert_eq!(gui.ok("status", json!({}))["route"]["accepting"], true);
}

fn exit_application(gui: &mut Gui) {
    let stopped = gui.ok("backend/shutdown", json!({"forUpdate":true,"detach":true}));
    assert_eq!(stopped["status"], "shutting_down");
    if let Some(mut child) = gui.child.take() {
        child.wait().unwrap();
    }
}

fn routed(config: &str) -> bool {
    config.contains("127.0.0.1") && config.contains("x-mycodex-route-token")
}

#[test]
fn exit_points_codex_to_the_default_directly_and_the_next_start_routes_again() {
    let mut gui = Gui::new();
    gui.start();
    gui.ok("gui/provider/save", save("relay-a"));
    let mut other = save("relay-b");
    other["baseUrl"] = json!("https://relay-b.invalid/v1");
    other["model"] = json!("model-b");
    other["models"][0]["model"] = json!("model-b");
    gui.ok("gui/provider/save", other);
    switch_gui(&gui, "relay-a", "to-a");
    gui.ok(
        "gui/stack/enter",
        json!({"defaultProviderId":"relay-a","memberIds":["relay-b"]}),
    );
    // The default changes after entering; the direct file must follow it.
    switch_gui(&gui, "relay-b", "to-b");
    let view = gui.ok("gui/stack/get", json!({}));
    let chosen = view["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|member| member["providerId"] == "relay-a")
        .and_then(|member| member["modelIds"][0].as_str())
        .unwrap()
        .to_string();
    let mut live: toml_edit::DocumentMut = gui.config().parse().unwrap();
    live["model"] = toml_edit::value(chosen.as_str());
    live["model_reasoning_effort"] = toml_edit::value("high");
    std::fs::write(gui.root.path().join("codex/config.toml"), live.to_string()).unwrap();

    exit_application(&mut gui);
    let direct = gui.config();
    assert!(!routed(&direct), "{direct}");
    assert!(direct.contains("https://relay-b.invalid/v1"), "{direct}");
    let live: toml::Value = direct.parse().unwrap();
    // The aggregated model has no direct form; the default's own one is used.
    assert_eq!(live["model"].as_str(), Some("model-b"), "{live}");
    assert_eq!(
        live["model_reasoning_effort"].as_str(),
        Some("high"),
        "{live}"
    );

    gui.start();
    let config = gui.config();
    assert!(routed(&config), "{config}");
    let live: toml::Value = config.parse().unwrap();
    assert_eq!(live["model"].as_str(), Some(chosen.as_str()), "{live}");
    assert_eq!(
        live["model_reasoning_effort"].as_str(),
        Some("high"),
        "{live}"
    );
    assert_eq!(gui.ok("status", json!({}))["route"]["accepting"], true);
    assert_eq!(gui.ok("gui/stack/get", json!({}))["active"], true);

    // A choice made in Codex while MyCodex was closed wins.
    exit_application(&mut gui);
    let mut live: toml_edit::DocumentMut = gui.config().parse().unwrap();
    live["model_reasoning_effort"] = toml_edit::value("low");
    std::fs::write(gui.root.path().join("codex/config.toml"), live.to_string()).unwrap();
    gui.start();
    let live: toml::Value = gui.config().parse().unwrap();
    assert_eq!(live["model"].as_str(), Some(chosen.as_str()), "{live}");
    assert_eq!(
        live["model_reasoning_effort"].as_str(),
        Some("low"),
        "{live}"
    );

    // A client switched to another endpoint meanwhile keeps it, as when it is
    // switched while routed: the next start stays direct.
    exit_application(&mut gui);
    let switched = gui
        .config()
        .replace("https://relay-b.invalid/v1", "https://elsewhere.invalid/v1");
    std::fs::write(gui.root.path().join("codex/config.toml"), &switched).unwrap();
    gui.start();
    assert_eq!(gui.config(), switched);
    assert_eq!(gui.ok("status", json!({}))["route"]["attached"], false);
    assert_eq!(gui.ok("gui/stack/get", json!({}))["active"], false);
}

#[test]
fn exit_points_codex_back_to_an_official_default_directly() {
    let mut gui = Gui::new();
    external_account(&gui, "alice", "team-workspace", "model-a");
    gui.start();
    let account = gui.ok("gui/provider/list", json!({}))["currentProviderId"]
        .as_str()
        .unwrap()
        .to_string();
    gui.ok("gui/provider/save", save("api"));
    gui.ok("gui/sessionHistory/set", json!({"unified":true}));
    gui.ok(
        "gui/stack/enter",
        json!({"defaultProviderId":account,"memberIds":["api"]}),
    );
    assert!(routed(&gui.config()));
    let auth = std::fs::read(gui.root.path().join("codex/auth.json")).unwrap();
    exit_application(&mut gui);
    let direct = gui.config();
    assert!(!routed(&direct), "{direct}");
    let live: toml::Value = direct.parse().unwrap();
    assert_eq!(
        live["model_providers"]["custom"]["requires_openai_auth"].as_bool(),
        Some(true),
        "{live}"
    );
    // The login is the client's own: exit leaves it as it is.
    assert_eq!(
        std::fs::read(gui.root.path().join("codex/auth.json")).unwrap(),
        auth
    );
    // Attaching an official route again needs a token refresh, which the
    // synthetic account cannot do offline; the restart is covered above.
}

#[test]
fn exit_keeps_the_route_of_a_provider_that_needs_conversion() {
    let mut gui = Gui::new();
    gui.start();
    let mut provider = save("chat");
    provider["kind"] = json!("chat_completions");
    gui.ok("gui/provider/save", provider);
    switch_gui(&gui, "chat", "to-chat");
    let before = gui.config();
    assert!(routed(&before), "{before}");
    exit_application(&mut gui);
    assert_eq!(gui.config(), before);
    gui.start();
    assert_eq!(gui.ok("status", json!({}))["route"]["accepting"], true);
}

#[test]
fn an_official_aggregation_default_needs_unified_history_and_the_route_credential() {
    let mut gui = Gui::new();
    external_account(&gui, "alice", "team-workspace", "model-a");
    gui.start();
    let account = gui.ok("gui/provider/list", json!({}))["currentProviderId"]
        .as_str()
        .unwrap()
        .to_string();
    gui.ok("gui/provider/save", save("api"));
    let view = gui.ok("gui/stack/get", json!({}));
    let row = view["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["providerId"] == account.as_str())
        .unwrap()
        .clone();
    assert_eq!(row["joinRefusal"], "stack_official_cannot_join", "{view}");
    assert_eq!(
        row["defaultRefusal"], "stack_official_requires_unified_history",
        "{view}"
    );
    let refused = gui.call("gui/stack/enter", json!({"defaultProviderId":account}));
    assert_eq!(
        refused["error"]["message"], "stack_official_requires_unified_history",
        "{refused}"
    );
    let refused = gui.call(
        "gui/stack/member/set",
        json!({"providerId":account,"enabled":true}),
    );
    assert_eq!(
        refused["error"]["message"], "stack_official_cannot_join",
        "{refused}"
    );

    gui.ok("gui/sessionHistory/set", json!({"unified":true}));
    let entered = gui.ok("gui/stack/enter", json!({"defaultProviderId":account}));
    assert_eq!(entered["active"], true, "{entered}");
    let config: toml::Value = gui.config().parse().unwrap();
    let mirror = &config["model_providers"]["custom"];
    assert_eq!(
        mirror["requires_openai_auth"].as_bool(),
        Some(true),
        "{config}"
    );
    assert!(mirror["base_url"].as_str().unwrap().contains("127.0.0.1"));
    assert!(mirror["http_headers"]
        .get("x-mycodex-route-token")
        .is_some());
    assert_eq!(gui.ok("status", json!({}))["route"]["accepting"], true);
    let refused = gui.call("gui/sessionHistory/set", json!({"unified":false}));
    assert_eq!(
        refused["error"]["message"], "stack_official_requires_unified_history",
        "{refused}"
    );

    gui.ok("gui/stack/exit", json!({}));
    assert!(!gui.config().contains("127.0.0.1"), "{}", gui.config());
}

#[test]
fn routed_compaction_is_admitted_only_with_the_route_credential() {
    use std::io::Read;
    let mut gui = Gui::new();
    gui.start();
    for id in ["relay-a", "relay-b"] {
        gui.ok("gui/provider/save", save(id));
    }
    switch_gui(&gui, "relay-a", "to-a");
    gui.ok(
        "gui/stack/enter",
        json!({"defaultProviderId":"relay-a","memberIds":["relay-b"]}),
    );
    let port = gui.ok("status", json!({}))["route"]["port"]
        .as_u64()
        .unwrap() as u16;
    let config: toml::Value = gui.config().parse().unwrap();
    let token = config["model_providers"]["custom"]["http_headers"]["x-mycodex-route-token"]
        .as_str()
        .unwrap()
        .to_string();
    let send = |header: &str| {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(20)))
            .unwrap();
        let body = "not json";
        write!(
            stream,
            "POST /v1/responses/compact HTTP/1.1\r\nHost: 127.0.0.1\r\n{header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut reply = String::new();
        let _ = stream.read_to_string(&mut reply);
        reply
    };
    let anonymous = send("");
    assert!(anonymous.starts_with("HTTP/1.1 401"), "{anonymous}");
    let admitted = send(&format!("x-mycodex-route-token: {token}\r\n"));
    assert!(!admitted.contains("route_not_supported"), "{admitted}");
    assert!(!admitted.starts_with("HTTP/1.1 401"), "{admitted}");
}

#[path = "support/mycodex_gui_provider_history.rs"]
mod provider_history;
