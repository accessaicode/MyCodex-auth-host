//! MyCodex: the clients' own MCP files are the latest truth. Before the store
//! writes, and whenever MyCodex lists MCP, it follows those files, so a later
//! projection (an MCP edit or a provider switch) never puts an older copy back.
//!
//! Codex is followed completely: new servers, edited servers, servers removed
//! from `config.toml` and servers written with `enabled = false`. The other
//! applications are followed only for membership, because their files cannot
//! hold every field a shared row carries; their edits are made in MyCodex.
//!
//! "Disabled for an application" has one meaning here, as in the original
//! service: the row's flag for that application is off and the entry is not in
//! the application's file. A stored row never keeps an `enabled` field.
use super::Result;
use crate::app_config::{AppType, McpApps, McpServer, MultiAppConfig};
use crate::error::AppError;
use crate::{AppState, McpService};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Applications besides Codex whose MCP list MyCodex manages once the user allows it.
pub(super) const EXTRA_APPS: [AppType; 3] = [AppType::Claude, AppType::Gemini, AppType::Agy];
const AUTHORIZED: &str = "mycodex.mcpApps";

/// Servers in one application's file: the spec without `enabled`, whether it is
/// on, and every id the file names, including entries the importer skipped.
struct Live {
    servers: HashMap<String, (Value, bool)>,
    present: HashSet<String>,
}

fn live_path(app: &AppType) -> Option<PathBuf> {
    match app {
        AppType::Codex => Some(crate::codex_config::get_codex_config_path()),
        AppType::Claude => Some(crate::config::get_claude_mcp_path()),
        AppType::Gemini => Some(crate::gemini_config::get_gemini_settings_path()),
        AppType::Agy => Some(agy_mcp_path()),
        _ => None,
    }
}

fn agy_mcp_path() -> PathBuf {
    crate::agy_config::customizations_dir().join("mcp_config.json")
}

fn read_live(app: &AppType) -> std::result::Result<Option<Live>, AppError> {
    let Some(path) = live_path(app) else {
        return Ok(None);
    };
    // The ids and the specs come from two reads; a file changed between them is
    // followed on the next pass instead of being half followed now.
    let before = std::fs::read(&path).ok();
    let live = read_live_once(app)?;
    if std::fs::read(&path).ok() != before {
        return Ok(None);
    }
    Ok(live)
}

fn read_live_once(app: &AppType) -> std::result::Result<Option<Live>, AppError> {
    // Antigravity's importer writes the store itself, so its file is read directly.
    if *app == AppType::Agy {
        if !agy_mcp_path().exists() {
            return Ok(None);
        }
        let mut live = Live {
            servers: HashMap::new(),
            present: HashSet::new(),
        };
        for (id, entry) in crate::mcp::agy::live_servers()? {
            live.present.insert(id.clone());
            if let Some(entry) = entry {
                live.servers.insert(id, entry);
            }
        }
        return Ok(Some(live));
    }
    let (present, import): (
        HashSet<String>,
        fn(&mut MultiAppConfig) -> std::result::Result<usize, AppError>,
    ) = match app {
        AppType::Codex => {
            if !crate::codex_config::get_codex_config_path().exists() {
                return Ok(None);
            }
            let text = crate::codex_config::read_and_validate_codex_config_text()?;
            let root: toml::Table = toml::from_str(&text)
                .map_err(|e| AppError::McpValidation(format!("config.toml: {e}")))?;
            let mut ids = HashSet::new();
            for table in [
                root.get("mcp_servers"),
                root.get("mcp").and_then(|m| m.get("servers")),
            ]
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_table)
            {
                ids.extend(table.keys().cloned());
            }
            (ids, crate::mcp::import_from_codex)
        }
        AppType::Claude => {
            if !crate::config::get_claude_mcp_path().exists() {
                return Ok(None);
            }
            let ids = crate::claude_mcp::read_mcp_servers_map()?
                .into_keys()
                .collect();
            (ids, crate::mcp::import_from_claude)
        }
        AppType::Gemini => {
            if !crate::gemini_config::get_gemini_settings_path().exists() {
                return Ok(None);
            }
            let ids = crate::gemini_mcp::read_mcp_servers_map()?
                .into_keys()
                .collect();
            (ids, crate::mcp::import_from_gemini)
        }
        _ => return Ok(None),
    };
    let mut temp = MultiAppConfig::default();
    import(&mut temp)?;
    let servers = temp
        .mcp
        .servers
        .unwrap_or_default()
        .into_iter()
        .map(|(id, server)| {
            let mut spec = server.server;
            let on = take_enabled(&mut spec) != Some(false);
            (id, (spec, on))
        })
        .collect();
    Ok(Some(Live { servers, present }))
}

/// Codex drops the fields only other clients read; its copy says nothing about them.
fn keep_non_codex_fields(stored: &Value, mut live: Value) -> Value {
    if let Some(object) = live.as_object_mut() {
        for key in crate::mcp::NON_CODEX_SERVER_FIELDS {
            if let Some(value) = stored.get(*key) {
                object
                    .entry(key.to_string())
                    .or_insert_with(|| value.clone());
            }
        }
    }
    live
}

fn take_enabled(spec: &mut Value) -> Option<bool> {
    spec.as_object_mut()
        .and_then(|object| object.remove("enabled"))
        .map(|value| value.as_bool() != Some(false))
}

/// Compares specs as data: key order and `45` against `45.0` are not edits.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().collect();
            keys.sort();
            Value::Object(
                keys.into_iter()
                    .map(|key| (key.clone(), canonical(&map[key])))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        Value::Number(number) if number.is_f64() => match number.as_f64() {
            Some(float) if float.fract() == 0.0 && float.abs() < 9.0e15 => json!(float as i64),
            _ => value.clone(),
        },
        _ => value.clone(),
    }
}

/// Brings the store in line with the applications' files. With `apply` false
/// it only tells whether anything would change. Returns whether it did.
pub(super) fn adopt(state: &AppState, apply: bool) -> Result<bool> {
    let (mut rows, unreadable) = state
        .db
        .get_mcp_server_rows()
        .map_err(|_| "mcp_read_failed")?
        .into_readable_and_unreadable_ids();
    let unreadable: HashSet<String> = unreadable.into_iter().collect();
    let mut changed: Vec<String> = Vec::new();
    let mut respecified: Vec<String> = Vec::new();
    let mut originals: HashMap<String, Value> = HashMap::new();
    let mark = |list: &mut Vec<String>, id: &str| {
        if !list.iter().any(|known| known == id) {
            list.push(id.to_string());
        }
    };
    // Rows imported before this rule carried Codex's own flag inside the spec.
    for row in rows.values_mut() {
        if let Some(on) = take_enabled(&mut row.server) {
            if !on {
                row.apps.codex = false;
            }
            mark(&mut changed, &row.id);
        }
    }
    // Only the store holding the claim follows or writes other applications' files.
    let mut extra = authorized(state)?;
    if !extra.is_empty() && !holds_claim() && !(apply && claim().is_ok()) {
        extra.clear();
    }
    let mut apps = vec![AppType::Codex];
    apps.extend(extra.iter().cloned());
    for app in apps {
        let live = match read_live(&app) {
            Ok(Some(live)) => live,
            Ok(None) => continue,
            Err(_) => {
                // The parser's message can quote the failing line, secrets included.
                log::warn!("MyCodex MCP: {} 的配置读不出来，本次不同步", app.as_str());
                continue;
            }
        };
        for (id, (spec, on)) in live.servers {
            if unreadable.contains(&id) {
                continue;
            }
            match rows.get_mut(&id) {
                Some(row) => {
                    let spec = if app == AppType::Codex {
                        keep_non_codex_fields(&row.server, spec)
                    } else {
                        spec
                    };
                    if app == AppType::Codex && canonical(&row.server) != canonical(&spec) {
                        originals
                            .entry(id.clone())
                            .or_insert_with(|| row.server.clone());
                        row.server = spec;
                        mark(&mut respecified, &id);
                        mark(&mut changed, &id);
                    }
                    if row.apps.is_enabled_for(&app) != on {
                        row.apps.set_enabled_for(&app, on);
                        mark(&mut changed, &id);
                    }
                }
                None => {
                    let mut flags = McpApps::default();
                    flags.set_enabled_for(&app, on);
                    rows.insert(
                        id.clone(),
                        McpServer {
                            id: id.clone(),
                            name: id.clone(),
                            server: spec,
                            apps: flags,
                            description: None,
                            homepage: None,
                            docs: None,
                            tags: Vec::new(),
                        },
                    );
                    mark(&mut changed, &id);
                }
            }
        }
        for row in rows.values_mut() {
            if row.apps.is_enabled_for(&app) && !live.present.contains(&row.id) {
                row.apps.set_enabled_for(&app, false);
                mark(&mut changed, &row.id);
            }
        }
    }
    if !apply || changed.is_empty() {
        return Ok(!changed.is_empty());
    }
    // A Codex edit reaches the other applications that share the row. Codex
    // itself is not rewritten: its file already says this. A row whose other
    // files cannot be written keeps its old spec, so the next pass tries again;
    // until then MCP writes are refused, as one would put the old spec back
    // into config.toml.
    let mut pending = false;
    for id in &respecified {
        let row = rows.get_mut(id).expect("respecified rows are known");
        for app in row.apps.enabled_apps() {
            if app == AppType::Codex || !extra.contains(&app) {
                continue;
            }
            if McpService::sync_server_to_app(row, &app).is_err() {
                log::warn!(
                    "MyCodex MCP: 无法把 {id} 的新配置写入 {}，下次再试",
                    app.as_str()
                );
                row.server = originals[id].clone();
                pending = true;
                break;
            }
        }
    }
    for id in &changed {
        state
            .db
            .save_mcp_server(&rows[id])
            .map_err(|_| "operation_unknown")?;
    }
    if pending {
        return Err(SYNC_PENDING);
    }
    Ok(true)
}

/// A Codex edit has not reached every application yet.
pub(super) const SYNC_PENDING: &str = "mcp_sync_pending";

/// Before another write, best effort: a busy route or an unreadable file must
/// not block the write itself.
pub(super) fn adopt_before_write(state: &AppState) {
    if let Ok(_gate) = super::gui::WriteGate::enter(state) {
        if let Err(error) = adopt(state, true) {
            log::warn!("MyCodex MCP: 写入前同步失败: {error}");
        }
    }
}

pub(super) fn parse_app(value: &Value) -> Result<AppType> {
    let id = value.as_str().ok_or("invalid_params")?;
    let app = <AppType as std::str::FromStr>::from_str(id).map_err(|_| "invalid_params")?;
    if app == AppType::Codex || EXTRA_APPS.contains(&app) {
        Ok(app)
    } else {
        Err("invalid_params")
    }
}

pub(super) fn detected(app: &AppType) -> bool {
    match app {
        AppType::Claude => {
            crate::config::get_claude_mcp_path().exists()
                || crate::config::get_claude_config_dir().exists()
        }
        AppType::Gemini => crate::gemini_config::get_gemini_dir().exists(),
        AppType::Agy => crate::agy_config::agy_dir().exists() || agy_mcp_path().exists(),
        AppType::Codex => true,
        _ => false,
    }
}

pub(super) fn authorized(state: &AppState) -> Result<Vec<AppType>> {
    let text = state
        .db
        .get_setting(AUTHORIZED)
        .map_err(|_| "mcp_read_failed")?
        .unwrap_or_default();
    let ids: Vec<String> = serde_json::from_str(&text).unwrap_or_default();
    Ok(EXTRA_APPS
        .iter()
        .filter(|app| ids.iter().any(|id| id == app.as_str()))
        .cloned()
        .collect())
}

pub(super) fn store_authorized(state: &AppState, apps: &[AppType]) -> Result<()> {
    let ids: Vec<&str> = apps.iter().map(AppType::as_str).collect();
    state
        .db
        .set_setting(AUTHORIZED, &json!(ids).to_string())
        .map_err(|_| "operation_unknown")
}

/// Every flag a row carries belongs to Codex or to an application the user allowed.
pub(super) fn ensure_known_apps(state: &AppState) -> Result<()> {
    let allowed = authorized(state)?;
    let rows = McpService::get_all_servers(state).map_err(|_| "mcp_read_failed")?;
    if rows.values().any(|row| {
        row.apps
            .enabled_apps()
            .iter()
            .any(|app| *app != AppType::Codex && !allowed.contains(app))
    }) {
        return Err("unsupported_target");
    }
    // A copied store still lists the applications another store now manages.
    let elsewhere = rows.values().any(|row| {
        row.apps
            .enabled_apps()
            .iter()
            .any(|app| *app != AppType::Codex)
    }) && !holds_claim();
    if elsewhere {
        return Err("mcp_apps_owned_elsewhere");
    }
    Ok(())
}

// One store per user account manages the other applications: release and
// development channels, and every Codex home, would otherwise overwrite each
// other's files. The claim names the owning store's data directory.
// Beside MyCodex's own per-user data: %LOCALAPPDATA%\MyCodex, ~/.local/share/MyCodex.
fn claim_file() -> Option<PathBuf> {
    let root = std::env::var_os("LOCALAPPDATA")
        .filter(|_| cfg!(windows))
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::config::get_home_dir().join(".local").join("share"));
    Some(root.join("MyCodex").join("mcp-app-owner.json"))
}

fn same_path(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    } else {
        left == right
    }
}

fn claimed_by(file: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(file).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value["dataDir"].as_str().map(PathBuf::from)
}

fn owned_elsewhere_at(file: &Path, ours: &Path) -> bool {
    // A claim whose store no longer exists is stale.
    claimed_by(file).is_some_and(|owner| !same_path(&owner, ours) && owner.is_dir())
}

fn claim_at(file: &Path, ours: &Path) -> Result<()> {
    use std::io::Write;
    match claimed_by(file) {
        Some(owner) if same_path(&owner, ours) => return Ok(()),
        Some(owner) if owner.is_dir() => return Err("mcp_apps_owned_elsewhere"),
        // shortcut: two stores dropping the same stale claim at once can both
        // win; add a cross-process lock if channels ever authorize together.
        Some(_) => {
            let _ = std::fs::remove_file(file);
        }
        // Unreadable: another store may be writing it right now; only an old one is dropped.
        None if file.exists() => {
            let old = std::fs::metadata(file)
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|time| time.elapsed().ok())
                .is_some_and(|age| age.as_secs() > 10);
            if !old {
                return Err("mcp_apps_owned_elsewhere");
            }
            let _ = std::fs::remove_file(file);
        }
        None => {}
    }
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(|_| "operation_unknown")?;
    }
    // Of two stores claiming at once, only one creates the file.
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(file)
    {
        Ok(mut claim) => claim
            .write_all(json!({ "dataDir": ours }).to_string().as_bytes())
            .map_err(|_| "operation_unknown"),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if claimed_by(file).is_some_and(|owner| same_path(&owner, ours)) {
                Ok(())
            } else {
                Err("mcp_apps_owned_elsewhere")
            }
        }
        Err(_) => Err("operation_unknown"),
    }
}

fn release_at(file: &Path, ours: &Path) {
    if claimed_by(file).is_some_and(|owner| same_path(&owner, ours)) {
        let _ = std::fs::remove_file(file);
    }
}

fn ours() -> Option<(PathBuf, PathBuf)> {
    Some((claim_file()?, super::runtime_paths()?.data_dir.clone()))
}

pub(super) fn owned_elsewhere() -> bool {
    ours().is_some_and(|(file, data)| owned_elsewhere_at(&file, &data))
}

/// This store holds the claim; without a data directory there is no one to share with.
fn holds_claim() -> bool {
    ours().map_or(true, |(file, data)| {
        claimed_by(&file).is_some_and(|owner| same_path(&owner, &data))
    })
}

pub(super) fn claim() -> Result<()> {
    match ours() {
        Some((file, data)) => claim_at(&file, &data),
        None => Ok(()),
    }
}

pub(super) fn release() {
    if let Some((file, data)) = ours() {
        release_at(&file, &data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Database;
    use crate::test_support::TestHome;
    use std::sync::Arc;

    fn state() -> AppState {
        AppState::new(Arc::new(Database::memory().unwrap()))
    }

    fn row(id: &str, server: Value, codex: bool) -> McpServer {
        McpServer {
            id: id.into(),
            name: id.into(),
            server,
            apps: McpApps {
                codex,
                ..Default::default()
            },
            description: None,
            homepage: None,
            docs: None,
            tags: Vec::new(),
        }
    }

    fn write_codex(home: &Path, text: &str) {
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(home.join(".codex/config.toml"), text).unwrap();
    }

    fn rows(state: &AppState) -> indexmap::IndexMap<String, McpServer> {
        McpService::get_all_servers(state).unwrap()
    }

    #[test]
    #[serial_test::serial]
    fn codex_file_is_followed_for_new_edited_disabled_and_removed_servers() {
        let home = TestHome::new();
        let state = state();
        for server in [
            row("edited", json!({"type":"stdio","command":"old"}), true),
            row("removed", json!({"type":"stdio","command":"gone"}), true),
            row(
                "same",
                json!({"type":"stdio","command":"keep","startup_timeout_sec":45}),
                true,
            ),
            row(
                "legacy",
                json!({"type":"stdio","command":"x","enabled":false}),
                true,
            ),
        ] {
            state.db.save_mcp_server(&server).unwrap();
        }
        write_codex(
            home.path(),
            "model = 'test'\n\
             [mcp_servers.edited]\ncommand = 'new'\n\
             [mcp_servers.same]\ncommand = 'keep'\nstartup_timeout_sec = 45.0\n\
             [mcp_servers.legacy]\ncommand = 'x'\nenabled = false\n\
             [mcp_servers.added]\ncommand = 'fresh'\nenabled = false\n",
        );

        assert!(
            adopt(&state, false).unwrap(),
            "a dry run reports the change"
        );
        assert_eq!(
            rows(&state)["edited"].server["command"],
            "old",
            "a dry run writes nothing"
        );
        assert!(adopt(&state, true).unwrap());
        let rows = rows(&state);
        assert_eq!(rows["edited"].server["command"], "new");
        assert!(rows["edited"].apps.codex);
        assert!(
            !rows["removed"].apps.codex,
            "removed from the file means off"
        );
        assert_eq!(
            rows["removed"].server["command"], "gone",
            "the row itself is kept"
        );
        assert!(!rows["legacy"].apps.codex);
        assert!(rows["legacy"].server.get("enabled").is_none());
        assert!(!rows["added"].apps.codex);
        assert!(rows["added"].server.get("enabled").is_none());
        assert_eq!(
            rows["same"].server["startup_timeout_sec"], 45,
            "45.0 is not an edit"
        );
        assert!(!adopt(&state, true).unwrap(), "a second pass finds nothing");
    }

    #[test]
    #[serial_test::serial]
    fn a_missing_codex_file_changes_nothing() {
        let _home = TestHome::new();
        let state = state();
        state
            .db
            .save_mcp_server(&row("kept", json!({"type":"stdio","command":"x"}), true))
            .unwrap();
        assert!(!adopt(&state, true).unwrap());
        assert!(rows(&state)["kept"].apps.codex);
    }

    #[test]
    #[serial_test::serial]
    fn other_applications_are_followed_for_membership_only_after_the_user_allows_them() {
        let home = TestHome::new();
        let state = state();
        let mut shared = row(
            "shared",
            json!({"type":"stdio","command":"codex-spec"}),
            false,
        );
        shared.apps.claude = true;
        state.db.save_mcp_server(&shared).unwrap();
        std::fs::write(
            home.path().join(".claude.json"),
            r#"{"mcpServers":{"claude-only":{"command":"npx"},"shared-edit":{"command":"x"}}}"#,
        )
        .unwrap();

        assert!(
            !adopt(&state, true).unwrap(),
            "nothing is followed before the user allows it"
        );
        let before = rows(&state);
        assert!(
            before["shared"].apps.claude,
            "an application not allowed is left alone"
        );
        assert!(!before.contains_key("claude-only"));

        store_authorized(&state, &[AppType::Claude]).unwrap();
        assert!(adopt(&state, true).unwrap());
        let after = rows(&state);
        assert!(after["claude-only"].apps.claude);
        assert!(!after["claude-only"].apps.codex);
        assert!(
            !after["shared"].apps.claude,
            "missing from ~/.claude.json means off"
        );
        assert_eq!(
            after["shared"].server["command"], "codex-spec",
            "Claude never edits the spec"
        );
    }

    #[test]
    fn spec_comparison_ignores_order_and_integral_floats() {
        assert_eq!(
            canonical(&json!({"b":1.0,"a":[2.0,{"y":1,"x":0.5}]})),
            canonical(&json!({"a":[2,{"x":0.5,"y":1}],"b":1}))
        );
        assert_ne!(canonical(&json!({"a":0.5})), canonical(&json!({"a":0})));
    }

    #[test]
    fn one_store_claims_the_other_applications() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("owner.json");
        let release = dir.path().join("release");
        let dev = dir.path().join("dev");
        std::fs::create_dir_all(&release).unwrap();
        std::fs::create_dir_all(&dev).unwrap();

        claim_at(&file, &release).unwrap();
        assert!(owned_elsewhere_at(&file, &dev));
        assert_eq!(claim_at(&file, &dev), Err("mcp_apps_owned_elsewhere"));
        release_at(&file, &dev);
        assert!(file.exists(), "only the owner releases its claim");
        release_at(&file, &release);
        assert!(!owned_elsewhere_at(&file, &dev));

        claim_at(&file, &release).unwrap();
        std::fs::remove_dir_all(&release).unwrap();
        assert!(
            !owned_elsewhere_at(&file, &dev),
            "a claim of a removed store is stale"
        );
        claim_at(&file, &dev).unwrap();
    }

    #[test]
    #[serial_test::serial]
    fn a_codex_edit_keeps_other_clients_fields_and_reaches_them_without_rewriting_codex() {
        let home = TestHome::new();
        let state = state();
        let mut shared = row(
            "shared",
            json!({"type":"stdio","command":"old","timeout":30000}),
            true,
        );
        shared.apps.claude = true;
        state.db.save_mcp_server(&shared).unwrap();
        store_authorized(&state, &[AppType::Claude]).unwrap();
        std::fs::write(
            home.path().join(".claude.json"),
            r#"{"mcpServers":{"shared":{"command":"old","timeout":30000}}}"#,
        )
        .unwrap();
        let codex = "model = 'test'\n\
                     [mcp.servers.shared]\ncommand = 'new'\n\
                     [mcp.servers.other]\ncommand = 'x'\n";
        write_codex(home.path(), codex);

        assert!(adopt(&state, true).unwrap());
        let stored = &rows(&state)["shared"];
        assert_eq!(stored.server["command"], "new");
        assert_eq!(
            stored.server["timeout"], 30000,
            "Codex cannot hold it, so its copy says nothing about it"
        );
        let claude: Value = serde_json::from_str(
            &std::fs::read_to_string(home.path().join(".claude.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(claude["mcpServers"]["shared"]["command"], "new");
        assert_eq!(
            std::fs::read_to_string(home.path().join(".codex/config.toml")).unwrap(),
            codex,
            "following config.toml never rewrites it, legacy tables included"
        );
        assert!(!adopt(&state, true).unwrap(), "a second pass finds nothing");
    }

    fn claude_command(home: &Path, id: &str) -> Value {
        let claude: Value =
            serde_json::from_str(&std::fs::read_to_string(home.join(".claude.json")).unwrap())
                .unwrap();
        claude["mcpServers"][id]["command"].clone()
    }

    #[test]
    #[serial_test::serial]
    fn a_codex_edit_reaches_only_authorized_applications() {
        let home = TestHome::new();
        let state = state();
        let mut shared = row("shared", json!({"type":"stdio","command":"old"}), true);
        shared.apps.claude = true;
        state.db.save_mcp_server(&shared).unwrap();
        std::fs::write(
            home.path().join(".claude.json"),
            r#"{"mcpServers":{"shared":{"command":"old"}}}"#,
        )
        .unwrap();
        write_codex(
            home.path(),
            "[mcp_servers.shared]
command = 'new'
",
        );

        assert!(adopt(&state, true).unwrap());
        assert_eq!(rows(&state)["shared"].server["command"], "new");
        assert_eq!(claude_command(home.path(), "shared"), "old");
    }

    #[test]
    #[serial_test::serial]
    fn a_codex_edit_that_cannot_reach_another_file_is_kept_waiting() {
        let home = TestHome::new();
        let state = state();
        let mut shared = row("shared", json!({"type":"stdio","command":"old"}), true);
        shared.apps.claude = true;
        state.db.save_mcp_server(&shared).unwrap();
        store_authorized(&state, &[AppType::Claude]).unwrap();
        std::fs::write(home.path().join(".claude.json"), "{ broken").unwrap();
        write_codex(
            home.path(),
            "[mcp_servers.shared]
command = 'new'
",
        );

        assert_eq!(adopt(&state, true), Err(SYNC_PENDING));
        assert_eq!(
            rows(&state)["shared"].server["command"],
            "old",
            "the next pass tries again"
        );
        std::fs::write(
            home.path().join(".claude.json"),
            r#"{"mcpServers":{"shared":{"command":"old"}}}"#,
        )
        .unwrap();
        assert!(adopt(&state, true).unwrap());
        assert_eq!(rows(&state)["shared"].server["command"], "new");
        assert_eq!(claude_command(home.path(), "shared"), "new");
    }

    #[test]
    #[serial_test::serial]
    fn enabling_one_legacy_server_keeps_the_others() {
        let home = TestHome::new();
        let state = state();
        write_codex(
            home.path(),
            "[mcp.servers.off]
command = 'a'
enabled = false
             [mcp.servers.on]
command = 'b'
",
        );
        assert!(adopt(&state, true).unwrap());
        McpService::toggle_app(&state, "off", AppType::Codex, true).unwrap();

        let text = std::fs::read_to_string(home.path().join(".codex/config.toml")).unwrap();
        let doc: toml::Table = toml::from_str(&text).unwrap();
        assert!(doc["mcp_servers"].get("off").is_some());
        assert!(doc["mcp"]["servers"].get("on").is_some(), "{text}");
        assert!(doc["mcp"]["servers"].get("off").is_none());
        assert!(!adopt(&state, true).unwrap(), "nothing looks removed");
        assert!(rows(&state)["on"].apps.codex);
    }

    #[test]
    #[serial_test::serial]
    fn writing_gemini_keeps_each_servers_own_timeout() {
        let home = TestHome::new();
        std::fs::create_dir_all(home.path().join(".gemini")).unwrap();
        let mut servers = HashMap::new();
        servers.insert("kept".to_string(), json!({"command":"a","timeout":120000}));
        servers.insert("plain".to_string(), json!({"command":"b"}));
        servers.insert(
            "converted".to_string(),
            json!({"command":"c","tool_timeout_sec":90}),
        );
        crate::gemini_mcp::set_mcp_servers_map(&servers).unwrap();

        let settings: Value = serde_json::from_str(
            &std::fs::read_to_string(home.path().join(".gemini/settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(settings["mcpServers"]["kept"]["timeout"], 120000);
        assert_eq!(settings["mcpServers"]["plain"]["timeout"], 60000);
        assert_eq!(settings["mcpServers"]["converted"]["timeout"], 90000);
    }

    #[test]
    #[serial_test::serial]
    fn the_proper_codex_table_wins_over_a_legacy_entry_of_the_same_name() {
        let home = TestHome::new();
        let state = state();
        write_codex(
            home.path(),
            "[mcp_servers.demo]\ncommand = 'proper'\n[mcp.servers.demo]\ncommand = 'legacy'\nenabled = false\n",
        );
        assert!(adopt(&state, true).unwrap());
        let stored = &rows(&state)["demo"];
        assert_eq!(stored.server["command"], "proper");
        assert!(stored.apps.codex);
    }

    #[test]
    #[serial_test::serial]
    fn antigravity_is_followed_for_membership_and_receives_codex_edits() {
        let home = TestHome::new();
        let state = state();
        assert!(!detected(&AppType::Agy));
        let dir = home.path().join(".gemini").join("config");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("mcp_config.json");
        let mut shared = row("shared", json!({"type":"stdio","command":"old"}), true);
        shared.apps.agy = true;
        state.db.save_mcp_server(&shared).unwrap();
        store_authorized(&state, &[AppType::Agy]).unwrap();
        std::fs::write(
            &file,
            r#"{"keep":1,"mcpServers":{"shared":{"command":"old","timeout":3000},"own":{"serverUrl":"https://example.test/mcp"},"off":{"command":"x","disabled":true}}}"#,
        )
        .unwrap();
        write_codex(home.path(), "[mcp_servers.shared]\ncommand = 'new'\n");

        assert!(detected(&AppType::Agy));
        assert!(adopt(&state, true).unwrap());
        let stored = rows(&state);
        assert!(stored["own"].apps.agy);
        assert_eq!(stored["own"].server["type"], "http");
        assert!(!stored["off"].apps.agy, "a disabled entry is off");
        assert_eq!(stored["shared"].server["command"], "new");
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(written["keep"], 1);
        assert_eq!(written["mcpServers"]["shared"]["command"], "new");
        assert_eq!(
            written["mcpServers"]["shared"]["timeout"], 3000,
            "its own options stay"
        );
        assert_eq!(written["mcpServers"]["off"]["disabled"], true);
        assert!(!adopt(&state, true).unwrap(), "a second pass finds nothing");
    }

    #[test]
    fn a_claim_being_written_by_another_store_is_not_taken() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("owner.json");
        let ours = dir.path().join("ours");
        std::fs::create_dir_all(&ours).unwrap();
        std::fs::write(&file, "").unwrap();
        assert_eq!(claim_at(&file, &ours), Err("mcp_apps_owned_elsewhere"));
        std::fs::remove_file(&file).unwrap();
        claim_at(&file, &ours).unwrap();
        claim_at(&file, &ours).unwrap();
        assert!(!owned_elsewhere_at(&file, &ours));
    }

    #[test]
    fn only_codex_and_the_listed_applications_are_accepted() {
        assert_eq!(parse_app(&json!("codex")), Ok(AppType::Codex));
        assert_eq!(parse_app(&json!("claude")), Ok(AppType::Claude));
        assert_eq!(parse_app(&json!("kimi")), Err("invalid_params"));
        assert_eq!(parse_app(&json!(1)), Err("invalid_params"));
    }
}
