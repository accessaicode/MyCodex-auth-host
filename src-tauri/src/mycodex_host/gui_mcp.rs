//! MyCodex MCP editor projection over the original service, which owns persistence
//! and the clients' files. `mcp_live` keeps the store in line with those files.
use super::{gui::WriteGate, gui_provider::hash, mcp_live, Host, Result};
use crate::app_config::{McpApps, McpServer};
use crate::McpService;
use serde_json::{json, Value};

fn live() -> Result<Value> {
    let text = crate::codex_config::read_and_validate_codex_config_text()
        .map_err(|_| "invalid_mcp_config")?;
    let root: toml::Table = toml::from_str(&text).map_err(|_| "invalid_mcp_config")?;
    for value in [
        root.get("mcp_servers"),
        root.get("mcp").and_then(|m| m.get("servers")),
    ]
    .into_iter()
    .flatten()
    {
        if !value.is_table() {
            return Err("invalid_mcp_config");
        }
    }
    Ok(
        json!({"servers":root.get("mcp_servers"),"legacy":root.get("mcp").and_then(|m|m.get("servers"))}),
    )
}

fn version(host: &Host) -> Result<String> {
    let servers = McpService::get_all_servers(&host.state).map_err(|_| "mcp_read_failed")?;
    Ok(hash(&json!({"stored":servers,"live":live()?})))
}

fn enabled(server: &McpServer) -> bool {
    server.apps.codex && server.server.get("enabled").and_then(Value::as_bool) != Some(false)
}

fn config(server: &McpServer) -> Result<Value> {
    let mut config = server.server.clone();
    let obj = config.as_object_mut().ok_or("invalid_mcp_config")?;
    if let Some(headers) = obj.remove("headers") {
        obj.insert("http_headers".into(), headers);
    }
    obj.insert("enabled".into(), json!(enabled(server)));
    Ok(config)
}

fn native_config(config: &Value) -> Result<Value> {
    let mut config = config.clone();
    let obj = config.as_object_mut().ok_or("invalid_mcp_config")?;
    obj.remove("enabled");
    if let Some(headers) = obj.remove("http_headers") {
        obj.insert("headers".into(), headers);
    }
    if !obj.contains_key("type") {
        let kind = if obj.get("url").is_some_and(Value::is_string) {
            "http"
        } else {
            "stdio"
        };
        obj.insert("type".into(), json!(kind));
    }
    match obj.get("type").and_then(Value::as_str) {
        Some("stdio") => {
            if obj.contains_key("url") {
                return Err("invalid_mcp_config");
            }
            if !obj
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            {
                return Err("invalid_mcp_config");
            }
        }
        Some("http" | "sse") => {
            if obj.contains_key("command") {
                return Err("invalid_mcp_config");
            }
            let url = obj
                .get("url")
                .and_then(Value::as_str)
                .ok_or("invalid_mcp_config")?;
            let url = reqwest::Url::parse(url).map_err(|_| "invalid_mcp_config")?;
            if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                return Err("invalid_mcp_config");
            }
        }
        _ => return Err("invalid_mcp_config"),
    }
    for key in ["env", "headers", "env_http_headers"] {
        if let Some(map) = obj.get(key) {
            if !map
                .as_object()
                .is_some_and(|m| m.values().all(Value::is_string))
            {
                return Err("invalid_mcp_config");
            }
        }
    }
    if obj
        .get("args")
        .is_some_and(|v| !v.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
    {
        return Err("invalid_mcp_config");
    }
    // Reject null/unsupported TOML before the service can partially save the DB.
    toml::to_string(&config).map_err(|_| "invalid_mcp_config")?;
    Ok(config)
}

fn apps(server: &McpServer) -> Value {
    let mut flags = serde_json::Map::new();
    flags.insert("codex".into(), json!(server.apps.codex));
    for app in mcp_live::EXTRA_APPS {
        flags.insert(app.as_str().into(), json!(server.apps.is_enabled_for(&app)));
    }
    Value::Object(flags)
}

fn list(host: &Host) -> Result<Value> {
    // Follow the clients' files first; while that cannot write, say what is waiting.
    let pending = match WriteGate::enter(&host.state) {
        Ok(_gate) => match mcp_live::adopt(&host.state, true) {
            Ok(_) => false,
            Err(mcp_live::SYNC_PENDING) => true,
            Err(error) => return Err(error),
        },
        Err(_) => mcp_live::adopt(&host.state, false).unwrap_or(false),
    };
    let rows = McpService::get_all_servers(&host.state)
        .map_err(|_| "mcp_read_failed")?
        .values()
        .map(|s| {
            Ok(json!({"id":s.id,"name":s.name,"config":config(s)?,"enabled":enabled(s),"apps":apps(s)}))
        })
        .collect::<Result<Vec<_>>>()?;
    let allowed = mcp_live::authorized(&host.state)?;
    let applications = mcp_live::EXTRA_APPS
        .iter()
        .map(|app| {
            json!({"id":app.as_str(),"detected":mcp_live::detected(app),
                "authorized":allowed.contains(app)})
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"servers":rows,"version":version(host)?,"applications":applications,
        "applicationsOwnedElsewhere":mcp_live::owned_elsewhere(),"externalChangesPending":pending}),
    )
}

/// Allowing an application imports what its file already lists; withdrawing it
/// only forgets the flags and leaves the application's file as it is.
fn set_application(host: &Host, params: &Value) -> Result<Value> {
    let app = mcp_live::parse_app(&params["app"])?;
    if app == crate::AppType::Codex {
        return Err("invalid_params");
    }
    let allow = params["authorized"].as_bool().ok_or("invalid_params")?;
    let mut allowed = mcp_live::authorized(&host.state)?;
    if allow {
        if !mcp_live::detected(&app) {
            return Err("mcp_app_not_detected");
        }
        mcp_live::claim()?;
        if !allowed.contains(&app) {
            allowed.push(app);
        }
        mcp_live::store_authorized(&host.state, &allowed)?;
        // Stored already; an edit still on its way to another file is retried later.
        match mcp_live::adopt(&host.state, true) {
            Ok(_) | Err(mcp_live::SYNC_PENDING) => {}
            Err(error) => return Err(error),
        }
    } else {
        for server in McpService::get_all_servers(&host.state)
            .map_err(|_| "mcp_read_failed")?
            .values()
            .filter(|server| server.apps.is_enabled_for(&app))
        {
            host.state
                .db
                .update_mcp_server_app_enabled(&server.id, &app, false)
                .map_err(|_| "operation_unknown")?;
        }
        allowed.retain(|known| *known != app);
        mcp_live::store_authorized(&host.state, &allowed)?;
        if allowed.is_empty() {
            mcp_live::release();
        }
    }
    Ok(json!({"saved":true}))
}

pub(super) fn handle(host: &Host, method: &str, params: &Value) -> Result<Value> {
    if method == "gui/mcp/list" {
        return list(host);
    }
    if !matches!(
        method,
        "gui/mcp/save"
            | "gui/mcp/delete"
            | "gui/mcp/import"
            | "gui/mcp/toggle"
            | "gui/mcp/apps/set"
    ) {
        return Err("method_not_supported");
    }
    // MCP rows are never the route in use, so they are stored beside routed requests too.
    let gate = WriteGate::enter(&host.state)?;
    if !gate.beside() {
        super::auto_capture::before_write(&host.state)?;
    }
    match mcp_live::adopt(&host.state, true) {
        Ok(_) => {}
        // Stopping to manage an application must not wait for that application's file.
        Err(mcp_live::SYNC_PENDING)
            if method == "gui/mcp/apps/set" && params["authorized"].as_bool() == Some(false) => {}
        Err(error) => return Err(error),
    }
    if params["expectedVersion"].as_str() != Some(version(host)?.as_str()) {
        return Err("version_conflict");
    }
    if method == "gui/mcp/apps/set" {
        return set_application(host, params);
    }
    mcp_live::ensure_known_apps(&host.state)?;
    if method == "gui/mcp/import" {
        let count = McpService::import_from_app(&host.state, &crate::AppType::Codex)
            .map_err(|_| "operation_unknown")?;
        return Ok(json!({"imported":count}));
    }
    let id = params["serverId"].as_str().ok_or("invalid_params")?;
    if id.trim().is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
        return Err("invalid_params");
    }
    let mut existing = McpService::get_all_servers(&host.state).map_err(|_| "mcp_read_failed")?;
    if method == "gui/mcp/toggle" {
        let app = mcp_live::parse_app(&params["app"])?;
        let enable = params["enabled"].as_bool().ok_or("invalid_params")?;
        if app != crate::AppType::Codex && !mcp_live::authorized(&host.state)?.contains(&app) {
            return Err("mcp_app_not_authorized");
        }
        if !existing.contains_key(id) {
            return Err("mcp_not_found");
        }
        if enable && app != crate::AppType::Codex {
            mcp_live::claim()?;
        }
        McpService::toggle_app(&host.state, id, app, enable).map_err(|_| "operation_unknown")?;
        return Ok(json!({"saved":true}));
    }
    if method == "gui/mcp/delete" {
        if !existing.contains_key(id) {
            return Err("mcp_not_found");
        }
        McpService::delete_server(&host.state, id).map_err(|_| "operation_unknown")?;
        // A disabled entry left in config.toml would be followed back in on the next list.
        let live = live()?;
        if ["servers", "legacy"]
            .iter()
            .any(|key| live[key].get(id).is_some())
        {
            crate::mcp::remove_server_from_codex(id).map_err(|_| "operation_unknown")?;
        }
        return Ok(json!({"deleted":true}));
    }
    if !existing.contains_key(id) {
        let live = live()?;
        if ["servers", "legacy"]
            .iter()
            .any(|key| live[key].get(id).is_some())
        {
            return Err("mcp_not_imported");
        }
    }
    let mut server = existing.shift_remove(id).unwrap_or_else(|| McpServer {
        id: id.into(),
        name: id.into(),
        server: json!({}),
        apps: McpApps {
            codex: true,
            ..Default::default()
        },
        description: None,
        homepage: None,
        docs: None,
        tags: Vec::new(),
    });
    let enable = params
        .get("enabled")
        .or_else(|| params["config"].get("enabled"));
    let enable = match enable {
        Some(v) => v.as_bool().ok_or("invalid_params")?,
        None => enabled(&server),
    };
    server.server = native_config(&params["config"])?;
    server.apps.codex = enable;
    McpService::upsert_server(&host.state, server).map_err(|_| "operation_unknown")?;
    if !enable {
        // Upsert removes only on true -> false. An external writer may have
        // recreated an already-disabled entry; an explicit disable must remove it.
        McpService::toggle_app(&host.state, id, crate::AppType::Codex, false)
            .map_err(|_| "operation_unknown")?;
    }
    Ok(json!({"saved":true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codex_editor_mapping_preserves_extensions_and_rejects_lossy_values() {
        let input = json!({"url":"https://example.invalid/mcp","http_headers":{"X-Key":"fake"},
            "enabled":false,"extension":{"nested":[{"keep":true}]}});
        let output = native_config(&input).unwrap();
        assert_eq!(output["type"], "http");
        assert_eq!(output["headers"]["X-Key"], "fake");
        assert_eq!(output["extension"], input["extension"]);
        assert!(output.get("enabled").is_none());
        assert!(native_config(&json!({"command":"test","extension":null})).is_err());
        assert!(native_config(&json!({"command":"test","env":{"secret":42}})).is_err());
    }
}
