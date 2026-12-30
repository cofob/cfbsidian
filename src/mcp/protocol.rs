//! JSON-RPC messages, and the rules of both generations of the protocol.

use axum::{
    Json,
    response::{IntoResponse, Response},
};
use base64::{Engine, prelude::BASE64_STANDARD};
use http::{HeaderMap, StatusCode};
use serde_json::{Value, json};

const MODERN: &str = "2026-07-28";
/// All versions, the newest first.
pub const VERSIONS: [&str; 5] = [MODERN, "2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const PARSE_ERROR: i64 = -32700;
const HEADER_MISMATCH: i64 = -32020;
const UNSUPPORTED_VERSION: i64 = -32022;

pub struct Request {
    pub id: Value,
    pub method: String,
    pub params: Value,
    pub version: &'static str,
}

impl Request {
    /// Reads and checks a message. A notification has no ID and gives None.
    pub fn read(headers: &HeaderMap, body: &[u8]) -> Result<Option<Self>, Failure> {
        let mut message: Value =
            serde_json::from_slice(body).map_err(|error| Failure::bad(PARSE_ERROR, error.to_string()))?;
        let Some(method) = message["method"].as_str().map(str::to_owned) else {
            return Err(Failure::bad(INVALID_REQUEST, "The body must be one JSON-RPC request"));
        };
        let id = message["id"].take();
        if id.is_null() {
            return Ok(None);
        }
        let mut request = Self { id, method, params: message["params"].take(), version: MODERN };
        match request.check(headers) {
            Ok(version) => {
                request.version = version;
                Ok(Some(request))
            }
            Err(failure) => Err(failure.of(&request)),
        }
    }

    /// Returns the version of the request.
    fn check(&self, headers: &HeaderMap) -> Result<&'static str, Failure> {
        let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
        let meta = &self.params["_meta"];
        let in_header = header("mcp-protocol-version");
        let in_body = meta[VERSION].as_str();

        // Older clients agree on a version with `initialize`, and send it later only in the header.
        if in_body.is_none() && in_header != Some(MODERN) {
            if self.method == "initialize" {
                let wanted = self.params["protocolVersion"].as_str();
                return Ok(wanted.and_then(known).filter(|&version| version != MODERN).unwrap_or(VERSIONS[1]));
            }
            return in_header.map_or(Ok("2025-03-26"), |version| known(version).ok_or_else(|| unsupported(version)));
        }

        let Some(version) = in_body else {
            return Err(Failure::bad(INVALID_PARAMS, format!("The field {VERSION} is missing in _meta")));
        };
        expect_header("MCP-Protocol-Version", in_header, version)?;
        let version = known(version).ok_or_else(|| unsupported(version))?;
        if !meta[CAPABILITIES].is_object() {
            return Err(Failure::bad(INVALID_PARAMS, format!("The field {CAPABILITIES} is missing in _meta")));
        }
        expect_header("Mcp-Method", header("mcp-method"), &self.method)?;
        let name = match self.method.as_str() {
            "tools/call" | "prompts/get" => self.params["name"].as_str(),
            "resources/read" => self.params["uri"].as_str(),
            _ => None,
        };
        if let Some(name) = name {
            expect_header("Mcp-Name", header("mcp-name"), name)?;
        }
        Ok(version)
    }

    pub fn is_modern(&self) -> bool {
        self.version == MODERN
    }

    /// A text parameter that the method needs.
    pub fn text(&self, name: &str) -> Result<&str, Failure> {
        self.params[name].as_str().ok_or_else(|| Failure::invalid(format!("The parameter {name} is missing")))
    }

    pub fn result(&self, mut result: Value, server_info: Value) -> Reply {
        if self.is_modern() {
            result["resultType"] = "complete".into();
            result["_meta"] = json!({ SERVER_INFO: server_info });
        }
        Reply(json!({ "jsonrpc": "2.0", "id": self.id, "result": result }))
    }
}

fn known(version: &str) -> Option<&'static str> {
    VERSIONS.into_iter().find(|&known| known == version)
}

fn unsupported(version: &str) -> Failure {
    let mut failure = Failure::bad(UNSUPPORTED_VERSION, "Unsupported protocol version");
    failure.data = Some(json!({ "supported": VERSIONS, "requested": version }));
    failure
}

/// The headers repeat some fields of the body for proxies. Both must say the same.
fn expect_header(name: &str, header: Option<&str>, expected: &str) -> Result<(), Failure> {
    let encoded = header.and_then(|value| value.strip_prefix("=?base64?")?.strip_suffix("?="));
    let decoded = encoded.map(|text| BASE64_STANDARD.decode(text).unwrap_or_default());
    let value = decoded.as_deref().or(header.map(str::as_bytes));
    if value == Some(expected.as_bytes()) {
        return Ok(());
    }
    Err(Failure::bad(HEADER_MISMATCH, format!("Header mismatch: {name} must be the same as in the body")))
}

pub struct Reply(pub Value);

impl IntoResponse for Reply {
    fn into_response(self) -> Response {
        Json(self.0).into_response()
    }
}

/// An error of the protocol. Errors of tools are results.
pub struct Failure {
    status: StatusCode,
    id: Value,
    code: i64,
    message: String,
    data: Option<Value>,
}

impl Failure {
    fn new(status: StatusCode, code: i64, message: impl Into<String>) -> Self {
        Self { status, id: Value::Null, code, message: message.into(), data: None }
    }

    fn bad(code: i64, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::OK, INVALID_PARAMS, message)
    }

    pub fn unknown_method(request: &Request) -> Self {
        // Old clients take a 404 as a session that ended.
        let status = if request.is_modern() { StatusCode::NOT_FOUND } else { StatusCode::OK };
        Self::new(status, METHOD_NOT_FOUND, format!("There is no method {}", request.method))
    }

    pub fn of(mut self, request: &Request) -> Self {
        self.id = request.id.clone();
        self
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let Some(data) = self.data {
            error["data"] = data;
        }
        (self.status, Json(json!({ "jsonrpc": "2.0", "id": self.id, "error": error }))).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(headers: &[(&'static str, &str)], body: Value) -> Result<Option<Request>, (u16, i64)> {
        let headers = headers.iter().map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap())).collect();
        Request::read(&headers, body.to_string().as_bytes()).map_err(|error| (error.status.as_u16(), error.code))
    }

    fn call(name: &str, version: &str) -> Value {
        let meta = json!({ VERSION: version, CAPABILITIES: {} });
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "_meta": meta } })
    }

    #[test]
    fn modern_requests_need_matching_headers() {
        let headers =
            |version, method, name| [("mcp-protocol-version", version), ("mcp-method", method), ("mcp-name", name)];
        assert!(read(&headers(MODERN, "tools/call", "a"), call("a", MODERN)).unwrap().unwrap().is_modern());
        assert!(read(&headers(MODERN, "tools/call", "=?base64?0Y8=?="), call("я", MODERN)).is_ok());
        for wrong in [
            headers(MODERN, "tools/call", "b"),
            headers(MODERN, "tools/list", "a"),
            headers("2025-11-25", "tools/call", "a"),
        ] {
            assert_eq!(read(&wrong, call("a", MODERN)).err(), Some((400, HEADER_MISMATCH)));
        }
        assert_eq!(read(&[], call("a", MODERN)).err(), Some((400, HEADER_MISMATCH)));
        let old = headers("1900-01-01", "tools/call", "a");
        assert_eq!(read(&old, call("a", "1900-01-01")).err(), Some((400, UNSUPPORTED_VERSION)));
        let bare = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
        assert_eq!(read(&[("mcp-protocol-version", MODERN)], bare).err(), Some((400, INVALID_PARAMS)));
    }

    #[test]
    fn old_clients_agree_on_a_version() {
        let hello = |version| json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": version } });
        assert_eq!(read(&[], hello("2025-06-18")).unwrap().unwrap().version, "2025-06-18");
        assert_eq!(read(&[], hello("2099-01-01")).unwrap().unwrap().version, "2025-11-25");
        assert_eq!(read(&[], hello(MODERN)).unwrap().unwrap().version, "2025-11-25");
        let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(read(&[], note).unwrap().is_none());
        assert_eq!(read(&[], json!([1])).err(), Some((400, INVALID_REQUEST)));
    }
}
