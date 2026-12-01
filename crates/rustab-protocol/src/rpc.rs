use crate::ids::{TabId, WindowId};
use crate::ProtocolError;
use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use std::fmt;
use std::marker::PhantomData;

pub const DEFAULT_REQUEST_ID: u64 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcCall {
    ListTabs,
    ListWindows,
    CloseTabs {
        tab_ids: Vec<TabId>,
    },
    MoveTabs {
        tab_ids: Vec<TabId>,
        window_id: WindowId,
        index: Option<i64>,
    },
    ActivateTab {
        tab_id: TabId,
    },
    OpenTab {
        url: String,
        window_id: Option<WindowId>,
        active: Option<bool>,
        index: Option<usize>,
    },
    Ping,
}

impl RpcCall {
    pub const fn method_name(&self) -> Option<&'static str> {
        match self {
            Self::ListTabs => Some("list_tabs"),
            Self::ListWindows => Some("list_windows"),
            Self::CloseTabs { .. } => Some("close_tabs"),
            Self::MoveTabs { .. } => Some("move_tabs"),
            Self::ActivateTab { .. } => Some("activate_tab"),
            Self::OpenTab { .. } => Some("open_tab"),
            Self::Ping => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcRequest {
    pub id: u64,
    pub call: RpcCall,
}

impl RpcRequest {
    pub fn new(call: RpcCall) -> Self {
        Self::with_id(DEFAULT_REQUEST_ID, call)
    }

    pub fn with_id(id: u64, call: RpcCall) -> Self {
        Self { id, call }
    }
}

#[derive(Serialize)]
struct EmptyParams {}

#[derive(Serialize)]
struct CloseTabsParams<'a> {
    tab_ids: &'a [TabId],
}

#[derive(Deserialize)]
struct CloseTabsParamsOwned {
    tab_ids: Vec<TabId>,
}

#[derive(Serialize)]
struct MoveTabsParams<'a> {
    tab_ids: &'a [TabId],
    window_id: WindowId,
    #[serde(skip_serializing_if = "Option::is_none")]
    index: Option<i64>,
}

#[derive(Deserialize)]
struct MoveTabsParamsOwned {
    tab_ids: Vec<TabId>,
    window_id: WindowId,
    #[serde(default)]
    index: Option<i64>,
}

#[derive(Serialize, Deserialize)]
struct ActivateTabParams {
    tab_id: TabId,
}

#[derive(Serialize)]
struct OpenTabParams<'a> {
    url: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    window_id: Option<WindowId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    active: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    index: Option<usize>,
}

#[derive(Deserialize)]
struct OpenTabParamsOwned {
    url: String,
    #[serde(default)]
    window_id: Option<WindowId>,
    #[serde(default)]
    active: Option<bool>,
    #[serde(default)]
    index: Option<usize>,
}

impl Serialize for RpcRequest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.call {
            RpcCall::Ping => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("id", &self.id)?;
                map.serialize_entry("type", "ping")?;
                map.end()
            }
            RpcCall::ListTabs => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("id", &self.id)?;
                map.serialize_entry("method", "list_tabs")?;
                map.serialize_entry("params", &EmptyParams {})?;
                map.end()
            }
            RpcCall::ListWindows => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("id", &self.id)?;
                map.serialize_entry("method", "list_windows")?;
                map.serialize_entry("params", &EmptyParams {})?;
                map.end()
            }
            RpcCall::CloseTabs { tab_ids } => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("id", &self.id)?;
                map.serialize_entry("method", "close_tabs")?;
                map.serialize_entry("params", &CloseTabsParams { tab_ids })?;
                map.end()
            }
            RpcCall::MoveTabs {
                tab_ids,
                window_id,
                index,
            } => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("id", &self.id)?;
                map.serialize_entry("method", "move_tabs")?;
                map.serialize_entry(
                    "params",
                    &MoveTabsParams {
                        tab_ids,
                        window_id: *window_id,
                        index: *index,
                    },
                )?;
                map.end()
            }
            RpcCall::ActivateTab { tab_id } => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("id", &self.id)?;
                map.serialize_entry("method", "activate_tab")?;
                map.serialize_entry("params", &ActivateTabParams { tab_id: *tab_id })?;
                map.end()
            }
            RpcCall::OpenTab {
                url,
                window_id,
                active,
                index,
            } => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("id", &self.id)?;
                map.serialize_entry("method", "open_tab")?;
                map.serialize_entry(
                    "params",
                    &OpenTabParams {
                        url,
                        window_id: *window_id,
                        active: *active,
                        index: *index,
                    },
                )?;
                map.end()
            }
        }
    }
}

#[derive(Deserialize)]
struct WireRpcRequest {
    id: u64,
    #[serde(default)]
    method: Option<String>,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    params: Option<Value>,
}

impl<'de> Deserialize<'de> for RpcRequest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WireRpcRequest::deserialize(deserializer)?;
        let params_or_empty = |params: Option<Value>| -> Value {
            params.unwrap_or_else(|| Value::Object(Map::new()))
        };

        let call = match (wire.method.as_deref(), wire.kind.as_deref()) {
            (None, Some("ping")) => RpcCall::Ping,
            (Some("list_tabs"), None) => {
                if let Some(params) = wire.params {
                    if !params.is_null() && !params.is_object() {
                        return Err(de::Error::custom("list_tabs params must be an object"));
                    }
                }
                RpcCall::ListTabs
            }
            (Some("list_windows"), None) => {
                if let Some(params) = wire.params {
                    if !params.is_null() && !params.is_object() {
                        return Err(de::Error::custom("list_windows params must be an object"));
                    }
                }
                RpcCall::ListWindows
            }
            (Some("close_tabs"), None) => {
                let params: CloseTabsParamsOwned =
                    serde_json::from_value(params_or_empty(wire.params))
                        .map_err(de::Error::custom)?;
                RpcCall::CloseTabs {
                    tab_ids: params.tab_ids,
                }
            }
            (Some("move_tabs"), None) => {
                let params: MoveTabsParamsOwned =
                    serde_json::from_value(params_or_empty(wire.params))
                        .map_err(de::Error::custom)?;
                RpcCall::MoveTabs {
                    tab_ids: params.tab_ids,
                    window_id: params.window_id,
                    index: params.index,
                }
            }
            (Some("activate_tab"), None) => {
                let params: ActivateTabParams =
                    serde_json::from_value(params_or_empty(wire.params))
                        .map_err(de::Error::custom)?;
                RpcCall::ActivateTab {
                    tab_id: params.tab_id,
                }
            }
            (Some("open_tab"), None) => {
                let params: OpenTabParamsOwned =
                    serde_json::from_value(params_or_empty(wire.params))
                        .map_err(de::Error::custom)?;
                RpcCall::OpenTab {
                    url: params.url,
                    window_id: params.window_id,
                    active: params.active,
                    index: params.index,
                }
            }
            (Some(method), _) => {
                return Err(de::Error::custom(format!("unknown method: {method}")));
            }
            (None, Some(kind)) => {
                return Err(de::Error::custom(format!("unknown message type: {kind}")));
            }
            (None, None) => {
                return Err(de::Error::custom("missing rpc method or ping type"));
            }
        };

        Ok(Self { id: wire.id, call })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RpcErrorCode {
    UnknownMethod,
    Timeout,
    Disconnected,
    InvalidRequest,
    InvalidParams,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: RpcErrorCode,
    pub message: String,
}

impl RpcError {
    pub fn new(code: RpcErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn from_message(message: impl Into<String>) -> Self {
        let message = message.into();
        let code = classify_rpc_error(&message);
        Self { code, message }
    }
}

fn classify_rpc_error(message: &str) -> RpcErrorCode {
    let lower = message.to_ascii_lowercase();
    if lower.contains("unknown method") {
        RpcErrorCode::UnknownMethod
    } else if lower == "request timed out" {
        RpcErrorCode::Timeout
    } else if lower == "browser disconnected" || lower == "response channel dropped" {
        RpcErrorCode::Disconnected
    } else if lower == "missing request id" {
        RpcErrorCode::InvalidRequest
    } else if lower.ends_with("must be an integer")
        || lower.ends_with("must be a number")
        || lower.ends_with("must be a non-empty array")
        || lower.ends_with("must be a non-empty string")
    {
        RpcErrorCode::InvalidParams
    } else {
        RpcErrorCode::Other
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RpcError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcOutcome<T> {
    Ok(T),
    Err(RpcError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcResponse<T = Value> {
    pub id: u64,
    pub outcome: RpcOutcome<T>,
}

impl<T> RpcResponse<T> {
    pub fn ok(id: u64, result: T) -> Self {
        Self {
            id,
            outcome: RpcOutcome::Ok(result),
        }
    }

    pub fn err(id: u64, error: RpcError) -> Self {
        Self {
            id,
            outcome: RpcOutcome::Err(error),
        }
    }

    pub fn into_result(self) -> Result<T, ProtocolError> {
        match self.outcome {
            RpcOutcome::Ok(value) => Ok(value),
            RpcOutcome::Err(error) => Err(ProtocolError::Rpc(error)),
        }
    }

    pub fn into_result_for_request(self, expected_id: u64) -> Result<T, ProtocolError> {
        if self.id != expected_id {
            return Err(ProtocolError::ResponseIdMismatch {
                expected: expected_id,
                actual: self.id,
            });
        }
        self.into_result()
    }
}

impl<T: Serialize> Serialize for RpcResponse<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("id", &self.id)?;
        match &self.outcome {
            RpcOutcome::Ok(result) => map.serialize_entry("result", result)?,
            RpcOutcome::Err(error) => map.serialize_entry("error", &error.message)?,
        }
        map.end()
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for RpcResponse<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RpcResponseVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for RpcResponseVisitor<T> {
            type Value = RpcResponse<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an RPC response object with id and either result or error")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut id: Option<u64> = None;
                let mut result: Option<T> = None;
                let mut error: Option<Value> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "id" => {
                            if id.is_some() {
                                return Err(de::Error::duplicate_field("id"));
                            }
                            id = Some(map.next_value()?);
                        }
                        "result" => {
                            if result.is_some() {
                                return Err(de::Error::duplicate_field("result"));
                            }
                            result = Some(map.next_value()?);
                        }
                        "error" => {
                            if error.is_some() {
                                return Err(de::Error::duplicate_field("error"));
                            }
                            error = Some(map.next_value()?);
                        }
                        _ => {
                            let _ = map.next_value::<de::IgnoredAny>()?;
                        }
                    }
                }

                let id = id.ok_or_else(|| de::Error::missing_field("id"))?;
                let outcome = match (result, error) {
                    (Some(value), None) => RpcOutcome::Ok(value),
                    (None, Some(err_value)) => {
                        let message = json_error_message(&err_value);
                        RpcOutcome::Err(RpcError::from_message(message))
                    }
                    (Some(_), Some(_)) => {
                        return Err(de::Error::custom(
                            "RPC response cannot contain both result and error",
                        ));
                    }
                    (None, None) => {
                        return Err(de::Error::custom(
                            "RPC response must contain either result or error",
                        ));
                    }
                };

                Ok(RpcResponse { id, outcome })
            }
        }

        deserializer.deserialize_map(RpcResponseVisitor(PhantomData))
    }
}

fn json_error_message(error: &Value) -> String {
    error
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| error.to_string())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireEnvelope {
    pub id: u64,
    #[serde(flatten)]
    pub body: Map<String, Value>,
}

impl WireEnvelope {
    pub fn error_reply(id: u64, message: impl Into<String>) -> Self {
        let mut body = Map::new();
        body.insert("error".to_string(), Value::String(message.into()));
        Self { id, body }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireErrorReply {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    pub error: String,
}

impl WireErrorReply {
    pub fn new(id: Option<u64>, error: impl Into<String>) -> Self {
        Self {
            id,
            error: error.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabInfo {
    pub id: TabId,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub active: bool,
    pub window_id: WindowId,
    #[serde(default)]
    pub index: i64,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: WindowId,
    #[serde(default)]
    pub focused: bool,
    #[serde(default, rename = "type")]
    pub window_type: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub incognito: bool,
    #[serde(default)]
    pub tab_count: u64,
    #[serde(default)]
    pub active_tab_id: Option<TabId>,
    #[serde(default)]
    pub active_tab_title: String,
    #[serde(default)]
    pub active_tab_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchItemFailure {
    pub id: TabId,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseTabsResult {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub closed: u64,
    #[serde(default)]
    pub failed: Vec<BatchItemFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveTabsResult {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub moved: u64,
    #[serde(default)]
    pub failed: Vec<BatchItemFailure>,
    #[serde(default)]
    pub tabs: Vec<TabInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivateTabResult {
    #[serde(default)]
    pub ok: bool,
}

pub type OpenTabResult = TabInfo;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PingResult {
    pub pong: bool,
    pub timestamp: u64,
}
