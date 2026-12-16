use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Query, State,
    },
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

use crate::rpc::{RpcError, RpcRequest, RpcResponse};
use crate::state::ServerState;

use super::{dispatch::dispatch_command, session_auth::has_valid_session};

/// Protocol-only WebSocket methods that do not participate in business command dispatch.
pub const WS_PROTOCOL_METHODS: &[&str] = &["event.subscribe", "event.unsubscribe", "ping"];

#[derive(Deserialize)]
pub struct WsAuthQuery {
    auth: Option<String>,
}

pub async fn upgrade_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<ServerState>>,
    Query(query): Query<WsAuthQuery>,
    headers: HeaderMap,
) -> impl IntoResponse {
    // Auth check with multiple methods:
    // 1. If auth_token (env var) is set, check query param
    // 2. If auth_config (web auth) is set, check cookie
    // 3. If neither is set, allow connection

    // Check query param auth (backward compatibility with CC_SWITCH_AUTH_TOKEN)
    if let Some(expected_token) = &state.auth_token {
        match query.auth.as_deref() {
            Some(token) if token == expected_token => {
                // Query param auth passed, proceed
                return ws.on_upgrade(move |socket| handle_socket(socket, state));
            }
            _ => {
                // Query param auth failed, but continue to check cookie if web auth is enabled
                if state.auth_config.is_none() {
                    // No web auth configured, fail the request
                    return StatusCode::UNAUTHORIZED.into_response();
                }
            }
        }
    }

    // Check cookie auth (web authentication)
    if state.auth_config.is_some() {
        if !has_valid_session(&state, &headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }

    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(socket: WebSocket, state: Arc<ServerState>) {
    let (mut ws_sender, mut ws_receiver) = socket.split();
    // 订阅集合由消息循环和事件转发任务共享（事件任务只读）。
    let subscriptions: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));

    // Channel for sending responses back to the WebSocket
    let (tx, mut rx) = mpsc::channel::<String>(32);

    // Task to send messages to WebSocket
    let send_task = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if ws_sender.send(Message::Text(msg)).await.is_err() {
                break;
            }
        }
    });

    // Event subscription task
    let mut event_rx = state.event_bus.subscribe();
    let event_tx = tx.clone();
    let event_subs = Arc::clone(&subscriptions);
    let event_task = tokio::spawn(async move {
        loop {
            match event_rx.recv().await {
                Ok(event) => {
                    let subscribed = event_subs
                        .lock()
                        .map(|subs| subs.contains(&event.name))
                        .unwrap_or(false);
                    if subscribed {
                        let notification = RpcResponse::notification(
                            "event",
                            serde_json::json!({
                                "name": event.name,
                                "payload": event.payload
                            }),
                        );
                        let text = serde_json::to_string(&notification).unwrap();
                        if event_tx.send(text).await.is_err() {
                            break;
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                // 事件洪峰导致落后时只丢弃旧事件，不断开连接（保持订阅继续收新事件）
                Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                    tracing::warn!("ws event receiver lagged, skipped {missed} events");
                }
            }
        }
    });

    // Message receiving loop
    while let Some(Ok(msg)) = ws_receiver.next().await {
        if let Message::Text(text) = msg {
            if let Some(response) = handle_message(&state, &subscriptions, &text).await {
                if tx.send(response).await.is_err() {
                    break;
                }
            }
        }
    }

    // Cleanup
    drop(tx);
    send_task.abort();
    event_task.abort();
}

async fn handle_message(
    state: &Arc<ServerState>,
    subscriptions: &Arc<Mutex<HashSet<String>>>,
    text: &str,
) -> Option<String> {
    let request: RpcRequest = match serde_json::from_str(text) {
        Ok(req) => req,
        Err(_) => {
            let err = RpcResponse::error(None, RpcError::parse_error());
            return Some(serde_json::to_string(&err).unwrap());
        }
    };

    // Notification (no response needed)
    if request.is_notification() {
        handle_notification(&request);
        return None;
    }

    let id = request.id.clone().unwrap();

    // System commands
    let response = match request.method.as_str() {
        "event.subscribe" => {
            let Some(event) = request
                .params
                .get("event")
                .and_then(|v| v.as_str())
                .filter(|name| !name.is_empty())
            else {
                let err = RpcResponse::error(Some(id), RpcError::invalid_params("missing 'event' field"));
                return Some(serde_json::to_string(&err).unwrap());
            };
            if let Ok(mut subs) = subscriptions.lock() {
                subs.insert(event.to_string());
            }
            RpcResponse::success(id, serde_json::json!({ "ok": true }))
        }
        "event.unsubscribe" => {
            let event = request
                .params
                .get("event")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if let Ok(mut subs) = subscriptions.lock() {
                subs.remove(event);
            }
            RpcResponse::success(id, serde_json::json!({ "ok": true }))
        }
        "ping" => RpcResponse::success(id, serde_json::json!({ "pong": true })),
        _ => {
            // Business commands
            match dispatch_command(state, &request.method, &request.params).await {
                Ok(result) => RpcResponse::success(id, result),
                Err(err) => RpcResponse::error(Some(id), err),
            }
        }
    };

    Some(serde_json::to_string(&response).unwrap())
}

fn handle_notification(request: &RpcRequest) {
    match request.method.as_str() {
        "ping" => { /* Ignore */ }
        _ => {
            tracing::debug!("Received notification: {}", request.method);
        }
    }
}
