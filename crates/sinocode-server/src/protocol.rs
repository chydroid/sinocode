// =============================================================================
// SinoCode Server - P1-3 严格协议握手（ClientHello / ServerHello）
// =============================================================================
// 协议契约 v1（见 .trae/documents/pi-p1-p2-implementation-plan.md §5.1）：
//
// - `POST /api/protocol/hello` 显式握手，返回服务端支持的版本区间；
// - 后续请求带头 `X-Protocol-Version: 1`：头存在且版本在区间内 → v1 严格模式
//   （请求体顶层未知字段 400）；版本越界 → 426 结构化错误；
// - 无头客户端视为 legacy：宽松解析、正常服务（兼容窗口），响应头仅提示弃用。
//
// v1 的严格性只覆盖请求体【顶层】字段；嵌套对象的未知字段不拒绝（v2 候选）。
// =============================================================================

use axum::body::Bytes;
use axum::extract::{FromRequest, Request};
use axum::http::{HeaderMap, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{extract::Request as AxumRequest, Json};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// 当前（最高）协议版本：只在发生不兼容变更时 +1
pub const CURRENT_PROTOCOL_VERSION: u32 = 1;
/// 仍可接受的最低协议版本：版本窗口下限
pub const MIN_PROTOCOL_VERSION: u32 = 1;

/// 协议版本协商头（请求与响应共用）
pub const PROTOCOL_HEADER: HeaderName = HeaderName::from_static("x-protocol-version");
/// legacy 客户端提示头（仅响应，不阻断）
pub const PROTOCOL_DEPRECATED_HEADER: HeaderName = HeaderName::from_static("x-protocol-deprecated");

/// v1 协商结果（由协议中间件插入请求扩展）
///
/// 扩展存在即代表客户端发送了受支持的 `X-Protocol-Version` 头；
/// 扩展缺失即 legacy 路径（宽松解析）。
#[derive(Debug, Clone, Copy)]
pub struct ProtocolMode {
    /// 协商后的协议版本
    pub version: u32,
}

/// 客户端握手请求（v1 顶层严格：未知字段直接拒绝）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientHello {
    /// 客户端名称（如 "sinocode-cli"）
    pub client_name: String,
    /// 客户端版本（如 "1.0.397"）
    pub client_version: String,
    /// 客户端期望使用的协议版本
    pub protocol_version: u32,
    /// 客户端声明的可选特性（可省略）
    #[serde(default)]
    pub features: Vec<String>,
}

/// 服务端握手响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerHello {
    /// 协商后使用的协议版本
    pub protocol_version: u32,
    /// 服务端接受的最低协议版本
    pub min_protocol_version: u32,
    /// 服务端应用版本
    pub server_version: String,
    /// 服务端支持的特性列表
    pub features: Vec<String>,
}

/// 版本是否落在服务端兼容窗口内
pub fn is_supported_version(version: u32) -> bool {
    (MIN_PROTOCOL_VERSION..=CURRENT_PROTOCOL_VERSION).contains(&version)
}

/// 服务端声明的特性集合（新特性只增不减）
pub fn server_features() -> Vec<String> {
    vec!["session-events".to_string(), "models-refresh".to_string()]
}

/// 426 结构化响应：协议版本不被接受
pub fn unsupported_version_response() -> Response {
    let body = serde_json::json!({
        "error": "protocol_version_unsupported",
        "supported": {
            "min": MIN_PROTOCOL_VERSION,
            "current": CURRENT_PROTOCOL_VERSION,
        },
        "message": format!(
            "不支持的协议版本，请使用 {MIN_PROTOCOL_VERSION}..={CURRENT_PROTOCOL_VERSION} 区间内的版本"
        ),
    });
    (StatusCode::UPGRADE_REQUIRED, Json(body)).into_response()
}

/// `POST /api/protocol/hello`
///
/// 无需认证外的额外状态；握手 DTO 自身 `deny_unknown_fields` 保证顶层严格。
pub async fn hello(Json(client): Json<ClientHello>) -> Response {
    if !is_supported_version(client.protocol_version) {
        return unsupported_version_response();
    }
    let server = ServerHello {
        protocol_version: CURRENT_PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        server_version: env!("CARGO_PKG_VERSION").to_string(),
        features: server_features(),
    };
    (StatusCode::OK, Json(server)).into_response()
}

/// 协议协商中间件
///
/// - `X-Protocol-Version` 缺失：legacy 路径，正常放行，响应追加提示头；
/// - 头存在且版本受支持：插入 [`ProtocolMode`] 扩展（v1 严格请求体）；
/// - 头存在但版本越界：直接 426 结构化响应，不进入 handler；
/// - 头值无法解析：400。
pub async fn protocol_middleware(
    headers: HeaderMap,
    mut request: AxumRequest,
    next: axum::middleware::Next,
) -> Response {
    let raw = headers
        .get(&PROTOCOL_HEADER)
        .map(|v| v.to_str().map(str::to_string));

    let mode = match raw {
        None => {
            // legacy 客户端：宽松服务，仅在响应头提示应尽快握手
            let mut response = next.run(request).await;
            let h = response.headers_mut();
            h.insert(&PROTOCOL_HEADER, CURRENT_PROTOCOL_VERSION.into());
            h.insert(
                &PROTOCOL_DEPRECATED_HEADER,
                "missing-handshake".parse().unwrap(),
            );
            return response;
        }
        Some(Ok(value)) => value,
        Some(Err(_)) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "invalid_protocol_version_header",
                    "message": "X-Protocol-Version 头必须是单个合法数字",
                })),
            )
                .into_response();
        }
    };

    let version: u32 = match mode.trim().parse() {
        Ok(v) => v,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "invalid_protocol_version_header",
                    "message": "X-Protocol-Version 头必须是 u32 数字",
                })),
            )
                .into_response();
        }
    };

    if !is_supported_version(version) {
        return unsupported_version_response();
    }

    request.extensions_mut().insert(ProtocolMode { version });
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(&PROTOCOL_HEADER, CURRENT_PROTOCOL_VERSION.into());
    response
}

// =============================================================================
// 顶层未知字段拒绝
// =============================================================================

/// 请求 DTO 声明其允许的顶层 JSON 字段。
///
/// 仅协商为 v1 的客户端生效；legacy 客户端始终走宽松解析。
/// 用 [`impl_known_fields!`] 宏生成实现，避免字段名单独维护。
pub trait KnownFields {
    /// 该 DTO 允许出现在请求体顶层的字段名
    const KNOWN_FIELDS: &'static [&'static str];
}

/// 为请求 DTO 生成 [`KnownFields`] 实现。
///
/// ```ignore
/// impl_known_fields!(ChatRequest, &["message", "model"]);
/// ```
#[macro_export]
macro_rules! impl_known_fields {
    ($ty:ty, [$($field:literal),* $(,)?]) => {
        impl $crate::protocol::KnownFields for $ty {
            const KNOWN_FIELDS: &'static [&'static str] = &[$($field),*];
        }
    };
}

/// 协议感知的 JSON 提取器。
///
/// - legacy（请求无受支持的 `X-Protocol-Version` 扩展）：与 `axum::Json<T>`
///   完全等价的宽松解析；
/// - v1：先解析为 `serde_json::Value`，拒绝顶层未知字段（400
///   `{"error":"unknown_field","field":"..."}`），再反序列化。
///
/// 嵌套对象的未知字段 v1 不拒绝（v2 候选，契约会写明）。
#[derive(Debug)]
pub struct NegotiatedJson<T>(pub T);

impl<T, S> FromRequest<S> for NegotiatedJson<T>
where
    T: DeserializeOwned + KnownFields,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let strict = req
            .extensions()
            .get::<ProtocolMode>()
            .copied()
            .map(|m| m.version);
        let bytes = Bytes::from_request(req, state)
            .await
            .map_err(|rejection| rejection.into_response())?;

        if strict.is_none() {
            return match serde_json::from_slice::<T>(&bytes) {
                Ok(value) => Ok(NegotiatedJson(value)),
                Err(err) => Err(invalid_body_response(&err.to_string())),
            };
        }

        // v1：顶层严格
        let value: serde_json::Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(err) => return Err(invalid_body_response(&err.to_string())),
        };
        let object = match value.as_object() {
            Some(obj) => obj,
            None => {
                return Err(invalid_body_response("请求体必须是 JSON 对象"));
            }
        };
        for key in object.keys() {
            if !T::KNOWN_FIELDS.iter().any(|known| known == key) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": "unknown_field",
                        "field": key,
                    })),
                )
                    .into_response());
            }
        }
        match serde_json::from_value::<T>(value) {
            Ok(parsed) => Ok(NegotiatedJson(parsed)),
            Err(err) => Err(invalid_body_response(&err.to_string())),
        }
    }
}

/// 400：请求体 JSON 解析/反序列化失败（legacy 与 v1 同形）
fn invalid_body_response(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({
            "error": "invalid_request_body",
            "message": message,
        })),
    )
        .into_response()
}
