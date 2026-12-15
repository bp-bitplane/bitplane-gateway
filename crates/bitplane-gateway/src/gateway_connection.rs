//! The gateway connection (`/ws`): JSON-RPC over WebSocket text messages,
//! `gateway.*` only, `gateway.hello` first.

use std::sync::Arc;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use bitplane_protocol::gateway::{
    GatewayHelloParams, GatewayHelloResult, GatewayHosts, GatewayHostsRestartParams,
    GatewayHostsSetIconParams,
};
use bitplane_protocol::hello::overlap;
use bitplane_protocol::{
    ErrorCode, Id, MIN_PROTOCOL_VERSION, Notification, PROTOCOL_VERSION, Request, Response,
    RpcError, method,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};

use crate::server::Gateway;

pub async fn serve(socket: WebSocket, gateway: Arc<Gateway>) {
    let _client = gateway.activity.enter();
    let (mut sink, mut stream) = socket.split();
    let mut hosts = gateway.hosts.subscribe();
    let mut shutdown = gateway.shutdown.clone();
    let mut helloed = false;
    let mut watching = false;
    // Replies to requests answered off the loop, e.g. a restart.
    let (replies, mut later) = tokio::sync::mpsc::unbounded_channel::<Response>();
    loop {
        tokio::select! {
            Some(response) = later.recv() => {
                if sink.send(reply(response)).await.is_err() {
                    return;
                }
            }
            message = stream.next() => {
                let text = match message {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Binary(_))) => {
                        let _ = sink.send(close(1003, "the gateway connection carries only JSON-RPC text")).await;
                        return;
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                };
                let request = match serde_json::from_str::<Request>(&text) {
                    Ok(request) => request,
                    Err(error) => {
                        let error = RpcError::new(RpcError::PARSE_ERROR, error.to_string());
                        let _ = sink.send(reply(Response::err(None, error))).await;
                        if !helloed {
                            return;
                        }
                        continue;
                    }
                };
                if !helloed {
                    match hello(request, &gateway) {
                        Ok(response) => {
                            helloed = true;
                            if sink.send(reply(response)).await.is_err() {
                                return;
                            }
                        }
                        Err(response) => {
                            let _ = sink.send(reply(response)).await;
                            let _ = sink.send(close(1008, "gateway.hello refused")).await;
                            return;
                        }
                    }
                    continue;
                }
                let response = match request.method.as_str() {
                    method::GATEWAY_HELLO => Response::err(
                        Some(request.id),
                        RpcError::protocol(ErrorCode::HelloRepeated, "gateway.hello was already answered", None),
                    ),
                    method::GATEWAY_HOSTS_WATCH => {
                        watching = true;
                        let current = hosts.borrow_and_update().clone();
                        Response::ok(request.id, to_value(&current))
                    }
                    method::GATEWAY_HOSTS_RESTART => match restart_params(request) {
                        Ok((id, params)) => {
                            let (gateway, replies) = (gateway.clone(), replies.clone());
                            tokio::spawn(async move {
                                let _ = replies.send(restart(id, params, &gateway).await);
                            });
                            continue;
                        }
                        Err(response) => response,
                    },
                    method::GATEWAY_HOSTS_SET_ICON => set_icon(request, &gateway),
                    method::GATEWAY_SHUTDOWN => {
                        if gateway.request_stop() {
                            Response::ok(request.id, json!({}))
                        } else {
                            Response::err(
                                Some(request.id),
                                RpcError::new(
                                    RpcError::SERVER_ERROR,
                                    "This gateway was started by its user and runs until they stop it",
                                ),
                            )
                        }
                    }
                    other => Response::err(
                        Some(request.id),
                        RpcError::new(RpcError::METHOD_NOT_FOUND, format!("unknown method {other}")),
                    ),
                };
                if sink.send(reply(response)).await.is_err() {
                    return;
                }
            }
            changed = hosts.changed(), if watching => {
                if changed.is_err() {
                    return;
                }
                let current: GatewayHosts = hosts.borrow_and_update().clone();
                let event = Notification::new(method::GATEWAY_HOSTS_CHANGED, Some(to_value(&current)));
                if sink.send(Message::Text(serde_json::to_string(&event).unwrap().into())).await.is_err() {
                    return;
                }
            }
            () = crate::server::stopped(&mut shutdown) => {
                let _ = sink.send(close(1001, "gateway shutting down")).await;
                return;
            }
        }
    }
}

fn restart_params(request: Request) -> Result<(Id, GatewayHostsRestartParams), Response> {
    match request.params.map(serde_json::from_value).transpose() {
        Ok(Some(params)) => Ok((request.id, params)),
        Ok(None) => Err(invalid_params(
            request.id,
            "gateway.hosts.restart needs params",
        )),
        Err(error) => Err(invalid_params(request.id, &error.to_string())),
    }
}

fn set_icon(request: Request, gateway: &Gateway) -> Response {
    let params: GatewayHostsSetIconParams =
        match request.params.map(serde_json::from_value).transpose() {
            Ok(Some(params)) => params,
            Ok(None) => return invalid_params(request.id, "gateway.hosts.setIcon needs params"),
            Err(error) => return invalid_params(request.id, &error.to_string()),
        };
    if !gateway.hosts.contains(&params.id) {
        return Response::err(
            Some(request.id),
            RpcError::protocol(ErrorCode::NotFound, format!("no host {}", params.id), None),
        );
    }
    if let Some(Err(error)) = params.icon.as_deref().map(crate::config::validate_icon) {
        return invalid_params(request.id, &error);
    }
    match gateway.set_icon(&params.id, params.icon) {
        Ok(()) => Response::ok(request.id, json!({})),
        Err(message) => Response::err(
            Some(request.id),
            RpcError::new(RpcError::SERVER_ERROR, message),
        ),
    }
}

/// Resolves once the local instance runs again; user-run hosts are the
/// user's to restart.
async fn restart(id: Id, params: GatewayHostsRestartParams, gateway: &Arc<Gateway>) -> Response {
    if gateway.ssh_hosts.contains_key(&params.id) {
        return Response::err(
            Some(id),
            RpcError::new(
                RpcError::SERVER_ERROR,
                "This daemon is run on the host; restart it there",
            ),
        );
    }
    match gateway
        .restart(&params.id, params.update.unwrap_or(false))
        .await
    {
        Some(Ok(())) => Response::ok(id, json!({})),
        // The phase is in the host's status.
        Some(Err((_, message))) => {
            Response::err(Some(id), RpcError::new(RpcError::SERVER_ERROR, message))
        }
        None => Response::err(
            Some(id),
            RpcError::protocol(ErrorCode::NotFound, format!("no host {}", params.id), None),
        ),
    }
}

/// The reply to the connection's first request: `Err` is sent and the
/// connection closes.
fn hello(request: Request, gateway: &Gateway) -> Result<Response, Response> {
    if request.method != method::GATEWAY_HELLO {
        return Err(Response::err(
            Some(request.id),
            RpcError::protocol(
                ErrorCode::HelloRequired,
                "the first request on a gateway connection must be gateway.hello",
                None,
            ),
        ));
    }
    let params: GatewayHelloParams = match request.params.map(serde_json::from_value).transpose() {
        Ok(Some(params)) => params,
        Ok(None) => return Err(invalid_params(request.id, "gateway.hello needs params")),
        Err(error) => return Err(invalid_params(request.id, &error.to_string())),
    };
    let Some(version) = overlap(
        (params.min_protocol_version, params.protocol_version),
        (MIN_PROTOCOL_VERSION, PROTOCOL_VERSION),
    ) else {
        return Err(Response::err(
            Some(request.id),
            RpcError::protocol(
                ErrorCode::VersionMismatch,
                format!(
                    "client speaks protocol {}..={}, this gateway {MIN_PROTOCOL_VERSION}..={PROTOCOL_VERSION}",
                    params.min_protocol_version, params.protocol_version
                ),
                Some(json!({
                    "minProtocolVersion": MIN_PROTOCOL_VERSION,
                    "protocolVersion": PROTOCOL_VERSION,
                })),
            ),
        ));
    };
    tracing::info!(client = %params.client.name, version = %params.client.version, "gateway connection");
    let result = GatewayHelloResult {
        protocol_version: version,
        gateway: gateway.info.clone(),
        daemon_version: crate::DAEMON_VERSION.into(),
    };
    Ok(Response::ok(request.id, to_value(&result)))
}

fn invalid_params(id: Id, message: &str) -> Response {
    Response::err(Some(id), RpcError::new(RpcError::INVALID_PARAMS, message))
}

fn reply(response: Response) -> Message {
    Message::Text(serde_json::to_string(&response).unwrap().into())
}

fn to_value(value: &impl serde::Serialize) -> Value {
    serde_json::to_value(value).expect("gateway messages serialize")
}

pub(crate) fn close(code: u16, reason: &str) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: truncate(reason, 123).into(),
    }))
}

/// A close reason may carry at most 123 bytes.
fn truncate(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
