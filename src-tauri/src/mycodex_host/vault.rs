//! Single-entry transfer over the target-local authenticated host connection.
use super::{gui, gui_provider as form, runtime_paths, service_error, Host, Result};
use crate::{AppType, ProviderService};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{json, Value};

fn target() -> Result<String> {
    let paths = runtime_paths().ok_or("runtime_not_initialized")?;
    Ok(form::hash(&json!([paths.codex_home, paths.data_dir])))
}

fn crypt(params: &Value, plain: Option<Value>) -> Result<Value> {
    let key = B64
        .decode(params["entryKey"].as_str().ok_or("vault_locked")?)
        .map_err(|_| "vault_locked")?;
    let aad = params["context"].as_str().ok_or("invalid_params")?;
    if !aad.starts_with("mycodex-vault-v1\n") || aad.len() > 512 {
        return Err("invalid_params");
    }
    let key = aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, &key).map_err(|_| "vault_locked")?,
    );
    let aad = aead::Aad::from(aad.as_bytes());
    if let Some(value) = plain {
        let mut nonce = [0; 12];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| "crypto_failed")?;
        let mut bytes = serde_json::to_vec(&value).map_err(|_| "invalid_entry")?;
        if bytes.len() > 48000 {
            return Err("entry_too_large");
        }
        key.seal_in_place_append_tag(aead::Nonce::assume_unique_for_key(nonce), aad, &mut bytes)
            .map_err(|_| "crypto_failed")?;
        let mut result = nonce.to_vec();
        result.extend(bytes);
        Ok(json!({"ciphertext":B64.encode(result)}))
    } else {
        let encoded = params["ciphertext"].as_str().ok_or("invalid_entry")?;
        if encoded.len() > 65536 {
            return Err("entry_too_large");
        }
        let mut data = B64.decode(encoded).map_err(|_| "invalid_entry")?;
        if data.len() < 28 {
            return Err("invalid_entry");
        }
        let (nonce, body) = data.split_at_mut(12);
        let nonce = aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| "invalid_entry")?;
        let plain = key
            .open_in_place(nonce, aad, body)
            .map_err(|_| "invalid_entry")?;
        serde_json::from_slice(plain).map_err(|_| "invalid_entry")
    }
}

fn safe_endpoint(value: &str) -> Result<()> {
    let url = reqwest::Url::parse(value).map_err(|_| "invalid_base_url")?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("invalid_base_url");
    }
    Ok(())
}

pub(super) fn handle(host: &Host, method: &str, p: &Value) -> Result<Value> {
    let identity = target()?;
    let state = &host.state;
    if method == "gui/vault/list" {
        let mut entries = Vec::new();
        for stored in ProviderService::list(state, AppType::Codex)
            .map_err(service_error)?
            .values()
        {
            let edited = form::snapshot(state, stored)?;
            if form::kind(&edited).is_ok_and(|k| k != "chatgpt") {
                let row = form::summary(state, stored, &edited)?;
                if row["hasApiKey"] == true {
                    entries.push(json!({"type":"apiKey","id":stored.id,"name":stored.name,"kind":row["kind"],"version":row["version"],"baseUrl":row["baseUrl"]}));
                }
            }
        }
        return Ok(json!({"target":identity,"entries":entries,"supportsSyncAll":true}));
    }
    if p["target"].as_str() != Some(identity.as_str()) {
        return Err("target_mismatch");
    }
    if method == "gui/vault/removeLocal" {
        return gui::handle(host, "gui/provider/delete", &json!({
            "providerId":p["providerId"], "expectedVersion":p["expectedVersion"], "apiKeyOnly":true
        }));
    }
    if method == "gui/vault/export" {
        let id = p["id"].as_str().ok_or("invalid_params")?;
        gui::valid_id(id)?;
        if p["type"] != "apiKey" {
            return Err("unsupported_credential_type");
        }
        let stored = form::stored(state, id)?;
        let edited = form::snapshot(state, &stored)?;
        if p["expectedVersion"] != form::version(&stored, &edited) {
            return Err("version_conflict");
        }
        let summary = form::summary(state, &stored, &edited)?;
        let (base, key) = edited.resolve_usage_credentials(&AppType::Codex);
        if summary["kind"] == "chatgpt" || key.is_empty() {
            return Err("invalid_entry");
        }
        safe_endpoint(&base)?;
        let row = json!({"format":1,"type":"apiKey","id":id,"name":edited.name,"kind":summary["kind"],"model":summary["model"],"baseUrl":summary["baseUrl"],"apiKey":key});
        let mut out = crypt(p, Some(row))?;
        out["baseUrl"] = summary["baseUrl"].clone();
        return Ok(out);
    }
    let write = match method {
        "gui/vault/preflight" | "gui/vault/describe" => false,
        "gui/vault/import" => true,
        _ => return Err("unknown_method"),
    };
    let row = crypt(p, None)?;
    if row["format"] != 1 {
        return Err("invalid_entry");
    }
    let id = row["id"].as_str().ok_or("invalid_entry")?;
    gui::valid_id(id)?;
    if method == "gui/vault/describe" {
        return Ok(
            json!({"type":row["type"],"id":id,"name":row["name"].as_str().or(row["credential"]["email"].as_str()).unwrap_or(id),"kind":row["kind"]}),
        );
    }
    if row["type"] != "apiKey" {
        return Err("unsupported_credential_type");
    }
    let endpoint = row["baseUrl"].as_str().ok_or("invalid_entry")?;
    safe_endpoint(endpoint)?;
    if !matches!(
        row["kind"].as_str(),
        Some("official_api" | "responses" | "chat_completions" | "anthropic")
    ) || row["apiKey"].as_str().is_none_or(str::is_empty)
    {
        return Err("invalid_entry");
    }
    let stored = state
        .db
        .get_provider_by_id(id, &AppType::Codex)
        .map_err(service_error)?;
    let mut matches_local = false;
    let version = if let Some(stored) = stored {
        let local = form::snapshot(state, &stored)?;
        if form::kind(&local)? == "chatgpt" {
            return Err("credential_type_conflict");
        }
        if !write {
            let summary = form::summary(state, &stored, &local)?;
            let (base, key) = local.resolve_usage_credentials(&AppType::Codex);
            matches_local = safe_endpoint(&base).is_ok()
                && row["apiKey"] == key && row["name"] == local.name
                && row["kind"] == summary["kind"] && row["model"] == summary["model"]
                && row["baseUrl"] == summary["baseUrl"];
        }
        form::version(&stored, &local)
    } else {
        String::new()
    };
    if !write {
        return Ok(
            json!({"type":"apiKey","id":id,"name":row["name"],"kind":row["kind"],"baseUrl":endpoint,"expectedVersion":version,"exists":!version.is_empty(),"matchesLocal":matches_local}),
        );
    }
    if p["expectedVersion"].as_str() != Some(version.as_str()) {
        return Err("version_conflict");
    }
    // An authorized retry also reloads direct and aggregate routes not reported as the current row.
    let live = p["allowLiveUpdate"] == true;
    let fields = json!({"id":id,"name":row["name"],"kind":row["kind"],"model":row["model"],"baseUrl":endpoint,"apiKey":row["apiKey"],"expectedVersion":version,"presetId":"custom","storeNewOnly":p["backgroundSync"] == true,
        "inactiveOnly":!live && (!version.is_empty() || p["backgroundSync"] != true)});
    let saved = gui::handle(host, "gui/provider/save", &fields)?;
    Ok(json!({"id":id,"version":saved["version"],"globalApplied":live || saved["globalApplied"] == true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encrypted_entry_binds_context_and_excludes_plaintext() {
        let mut p = json!({"entryKey":B64.encode([7u8;32]),"context":"mycodex-vault-v1\na"});
        let row = json!({"apiKey":"synthetic-value-only"});
        let out = crypt(&p, Some(row.clone())).unwrap();
        assert!(!out.to_string().contains("synthetic-value-only"));
        p["ciphertext"] = out["ciphertext"].clone();
        assert_eq!(crypt(&p, None).unwrap(), row);
        p["context"] = json!("mycodex-vault-v1\nb");
        assert!(crypt(&p, None).is_err());
    }
}
