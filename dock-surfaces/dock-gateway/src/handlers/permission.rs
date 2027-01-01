use serde_json::{json, Value};

use dock_spine::{PermissionOptionKind, Permissions, PERMISSIONS};

use crate::handle::GatewayHandle;
use crate::protocol::RpcError;
use crate::threads;

pub fn resolve(gateway: &GatewayHandle, params: Value) -> Result<Value, RpcError> {
    let decision = params.get("decision").and_then(Value::as_str).unwrap_or("");
    let always = params
        .get("always")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let kind = match (decision, always) {
        ("approve", true) => PermissionOptionKind::AllowAlways,
        ("approve", false) => PermissionOptionKind::AllowOnce,
        ("deny", true) => PermissionOptionKind::RejectAlways,
        ("deny", false) => PermissionOptionKind::RejectOnce,
        ("allow_once" | "AllowOnce", _) => PermissionOptionKind::AllowOnce,
        ("allow_always" | "AllowAlways", _) => PermissionOptionKind::AllowAlways,
        ("reject_once" | "RejectOnce", _) => PermissionOptionKind::RejectOnce,
        ("reject_always" | "RejectAlways", _) => PermissionOptionKind::RejectAlways,
        _ => return Err(RpcError::invalid_params("decision must be approve or deny")),
    };
    let page = threads::resolve_param(gateway, &params)?;
    let perms = page
        .ctx
        .get::<Permissions>(PERMISSIONS)
        .ok_or_else(|| RpcError::app("unavailable", "permissions service is not mounted"))?;
    // 带了 `requestId` 就只批那一条：它已经不在了（批过、那一轮停了、换成了别的请求），
    // 回错而不是批掉排在最前面的另一条。不带是老客户端，照旧批队首。
    let request = params
        .get("requestId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let note = params
        .get("reason")
        .and_then(Value::as_str)
        .map(str::to_string);
    let resolved = match request {
        Some(id) => match gateway.permission_seq(&page.identity, id) {
            Some(seq) => perms.resolve_seq(seq, kind, note),
            None => false,
        },
        None => perms.resolve(kind),
    };
    if !resolved {
        return Err(match request {
            Some(_) => RpcError::app(
                "stale_request",
                "这条审批已经不在了（批过了，或那一轮已经停了）",
            ),
            None => RpcError::app("empty_queue", "no pending permission request"),
        });
    }
    Ok(json!({ "ok": true, "resumed": true }))
}
