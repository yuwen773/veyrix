use crate::plugin_runtime::{
    LeaseHandle, LeaseResolutionError, LeaseToken, PluginRegistry, ResolvedPlugin,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tauri::{State, Webview};

const LEASE_LIFETIME: Duration = Duration::from_secs(60);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

pub trait PluginRouter: Send + Sync {
    fn invoke(
        &self,
        plugin_id: &str,
        command: &str,
        payload: Value,
        deadline: Instant,
    ) -> Result<Value, String>;

    fn shutdown(&self) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Default)]
pub struct PluginBridgeState {
    registry: Arc<PluginRegistry>,
    routers: Mutex<HashMap<String, Arc<dyn PluginRouter>>>,
}

impl PluginBridgeState {
    pub fn issue_lease(&self, plugin_id: &str) -> Result<LeaseHandle, String> {
        self.registry
            .issue(plugin_id, LEASE_LIFETIME)
            .map_err(|_| "unable to issue plugin lease".into())
    }

    pub fn register_router(
        &self,
        plugin_id: &str,
        router: Arc<dyn PluginRouter>,
    ) -> Result<(), String> {
        let mut routers = self
            .routers
            .lock()
            .map_err(|_| "plugin router registry is unavailable".to_string())?;
        routers.insert(plugin_id.to_owned(), router);
        Ok(())
    }

    pub fn unregister_router(&self, plugin_id: &str) -> Result<bool, String> {
        let mut routers = self
            .routers
            .lock()
            .map_err(|_| "plugin router registry is unavailable".to_string())?;
        let Some(router) = routers.get(plugin_id).cloned() else {
            return Ok(false);
        };
        router.shutdown()?;
        routers.remove(plugin_id);
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn dispatch_for_test(
        &self,
        label: &str,
        request: &BridgeRequest,
    ) -> Result<Value, BridgeError> {
        self.dispatch(&self.resolve(label, request)?, request)
    }

    fn resolve(
        &self,
        webview_label: &str,
        request: &BridgeRequest,
    ) -> Result<ResolvedPlugin, BridgeError> {
        let token = LeaseToken::try_parse(&request.lease_token)
            .ok_or(BridgeError::invalid("invalid lease token"))?;
        self.registry
            .resolve_claim(webview_label, &token, &request.claimed_plugin_id)
            .map_err(bridge_resolution_error)
    }

    fn dispatch(
        &self,
        resolved: &ResolvedPlugin,
        request: &BridgeRequest,
    ) -> Result<Value, BridgeError> {
        if !valid_command(&request.command) {
            return Err(BridgeError::invalid("invalid plugin command"));
        }
        if request.command == "bridge.ping" {
            return Ok(json!({
                "pluginId": resolved.plugin_id().as_str(),
                "webviewLabel": resolved.webview_label().as_str(),
            }));
        }
        let router = self
            .routers
            .lock()
            .map_err(|_| BridgeError::internal("plugin router registry is unavailable"))?
            .get(resolved.plugin_id().as_str())
            .cloned()
            .ok_or_else(|| BridgeError::unavailable("plugin worker is unavailable"))?;
        router
            .invoke(
                resolved.plugin_id().as_str(),
                &request.command,
                request.payload.clone(),
                Instant::now() + COMMAND_TIMEOUT,
            )
            .map_err(BridgeError::worker)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BridgeRequest {
    pub lease_token: String,
    pub claimed_plugin_id: String,
    pub command: String,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeResponse {
    pub plugin_id: String,
    pub command: String,
    pub result: Value,
}

#[derive(Debug, Serialize)]
pub struct BridgeError {
    code: &'static str,
    message: String,
}

impl BridgeError {
    fn invalid(message: &str) -> Self {
        Self {
            code: "invalid_request",
            message: message.into(),
        }
    }

    fn permission(message: &str) -> Self {
        Self {
            code: "permission_denied",
            message: message.into(),
        }
    }

    fn unavailable(message: &str) -> Self {
        Self {
            code: "unavailable",
            message: message.into(),
        }
    }

    fn internal(message: &str) -> Self {
        Self {
            code: "internal",
            message: message.into(),
        }
    }

    fn worker(message: String) -> Self {
        Self {
            code: "worker_error",
            message,
        }
    }
}

fn bridge_resolution_error(error: LeaseResolutionError) -> BridgeError {
    match error {
        LeaseResolutionError::HostLabel
        | LeaseResolutionError::IdentityMismatch
        | LeaseResolutionError::ClaimedPluginIdMismatch => {
            BridgeError::permission("plugin identity does not match this WebView")
        }
        LeaseResolutionError::Inactive(_) | LeaseResolutionError::Expired => {
            BridgeError::unavailable("plugin lease is not active")
        }
        LeaseResolutionError::RegistryUnavailable => {
            BridgeError::internal("plugin lease registry is unavailable")
        }
    }
}

fn valid_command(command: &str) -> bool {
    (1..=96).contains(&command.len())
        && command
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.')
        && command
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
}

#[tauri::command]
pub fn plugin_bridge_invoke(
    webview: Webview,
    state: State<'_, PluginBridgeState>,
    request: BridgeRequest,
) -> Result<BridgeResponse, BridgeError> {
    let resolved = state.resolve(webview.label(), &request)?;
    let token = LeaseToken::try_parse(&request.lease_token)
        .ok_or(BridgeError::invalid("invalid lease token"))?;
    state
        .registry
        .refresh(resolved.webview_label().as_str(), &token, LEASE_LIFETIME)
        .map_err(bridge_resolution_error)?;
    let result = state.dispatch(&resolved, &request)?;
    Ok(BridgeResponse {
        plugin_id: resolved.plugin_id().as_str().to_owned(),
        command: request.command,
        result,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_identity_comes_from_the_webview_and_lease() {
        let state = PluginBridgeState::default();
        let lease = state
            .issue_lease("official.traffic-monitor")
            .expect("issue lease");
        let request = BridgeRequest {
            lease_token: lease.token().to_string(),
            claimed_plugin_id: "official.traffic-monitor".into(),
            command: "bridge.ping".into(),
            payload: Value::Null,
        };

        let resolved = state
            .resolve(lease.webview_label().as_str(), &request)
            .expect("resolve plugin");
        let result = state.dispatch(&resolved, &request).expect("bridge ping");

        assert_eq!(result["pluginId"], "official.traffic-monitor");
        assert_eq!(
            result["webviewLabel"],
            "veyrix-plugin-official:traffic-monitor"
        );
    }

    #[test]
    fn a_claimed_identity_cannot_escape_the_webview_lease() {
        let state = PluginBridgeState::default();
        let lease = state
            .issue_lease("official.traffic-monitor")
            .expect("issue lease");
        let request = BridgeRequest {
            lease_token: lease.token().to_string(),
            claimed_plugin_id: "official.other-plugin".into(),
            command: "bridge.ping".into(),
            payload: Value::Null,
        };

        assert!(matches!(
            state.resolve(lease.webview_label().as_str(), &request),
            Err(BridgeError {
                code: "permission_denied",
                ..
            })
        ));
    }

    #[test]
    fn routers_can_be_removed_during_uninstall() {
        struct Echo;

        impl PluginRouter for Echo {
            fn invoke(
                &self,
                _plugin_id: &str,
                _command: &str,
                payload: Value,
                _deadline: Instant,
            ) -> Result<Value, String> {
                Ok(payload)
            }
        }

        let state = PluginBridgeState::default();
        state
            .register_router("official.traffic-monitor", Arc::new(Echo))
            .unwrap();
        assert!(state.unregister_router("official.traffic-monitor").unwrap());
        assert!(!state.unregister_router("official.traffic-monitor").unwrap());
    }
}
