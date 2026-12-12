use std::time::{SystemTime, UNIX_EPOCH};

use lenscore::{
    Annotation, AnnotationIntent, AnnotationSeverity, AnnotationStatus, LensEventEnvelope,
    MessageRole, Session, SurfaceKind, TargetDescriptor,
};
use serde::{Deserialize, Serialize};

/// Current UTC wall-clock timestamp in milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Response body for `GET /health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    pub protocol_version: u32,
    pub pid: u32,
    pub uptime_ms: u64,
    pub session_count: usize,
    pub pending_count: usize,
    pub sequence: u64,
}

/// Request body for `POST /sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    pub surface_kind: SurfaceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_pid: Option<u32>,
    pub url_or_window: String,
}

/// Response body for `GET /sessions/:id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetailResponse {
    pub session: Session,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_target: Option<TargetDescriptor>,
    pub picker_enabled: bool,
    #[serde(default)]
    pub annotations: Vec<Annotation>,
}

/// Request body for `POST /sessions/:id/selection`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetSelectionRequest {
    #[serde(default)]
    pub target: Option<TargetDescriptor>,
}

/// Response body for `POST /sessions/:id/selection`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionResponse {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_target: Option<TargetDescriptor>,
}

/// Request body for `POST /sessions/:id/picker`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetPickerRequest {
    pub enabled: bool,
}

/// Response body for `POST /sessions/:id/picker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickerResponse {
    pub session_id: String,
    pub picker_enabled: bool,
}

/// Request body for `POST /sessions/:id/annotations`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAnnotationRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub target: TargetDescriptor,
    #[serde(default)]
    pub pin_offset: [f32; 2],
    pub comment: String,
    pub intent: AnnotationIntent,
    pub severity: AnnotationSeverity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_path: Option<String>,
}

/// Request body for `PATCH /annotations/:id`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAnnotationRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AnnotationStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<AnnotationIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<AnnotationSeverity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<MessageRole>,
}

/// Response body for `DELETE /annotations/:id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteAnnotationResponse {
    pub deleted: bool,
    pub annotation_id: String,
}

/// Request body for `POST /annotations/:id/thread`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddThreadMessageRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub role: MessageRole,
    pub content: String,
}

/// Response body for `GET /watch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchResponse {
    #[serde(default)]
    pub events: Vec<LensEventEnvelope>,
    pub last_sequence: u64,
    pub timed_out: bool,
}

/// Standardized JSON error payload returned by the Hub HTTP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorResponse {
    pub status: u16,
    pub code: String,
    pub error: String,
}
