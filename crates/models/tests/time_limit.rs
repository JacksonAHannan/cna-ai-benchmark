//! A bounded turn stops a stalled call and gets one forced plan.

use async_trait::async_trait;
use cna_engine::{Action, ActionError, GameState, Observation, Side};
use cna_models::{
    build_watched_agent, run_streaming_with_time_limit, Agent, AgentConfig, ModelError, Provider,
    Thought, TurnClock, Watcher,
};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
    let mut request = Vec::new();
    let mut buffer = [0u8; 65536];
    loop {
        let n = socket.read(&mut buffer).await.unwrap();
        if n == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..n]);
        let text = String::from_utf8_lossy(&request).to_string();
        let Some(end) = text.find("\r\n\r\n") else {
            continue;
        };
        let length: usize = text[..end]
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().parse().unwrap())
            })
            .unwrap_or(0);
        if request.len() >= end + 4 + length {
            break;
        }
    }
    String::from_utf8_lossy(&request).to_string()
}

fn config(url: &str) -> AgentConfig {
    AgentConfig {
        provider: Provider::OpenAiCompatible,
        base_url: Some(url.to_string()),
        api_key: Some("key".to_string()),
        ..AgentConfig::mock("limited")
    }
}

#[tokio::test]
async fn a_stalled_call_is_stopped_and_the_forced_plan_keeps_the_partial_reasoning() {
    let plan = r#"{"choices":[{"delta":{"content":"[{\"type\":\"endTurn\"}]"}}]}"#;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let server = tokio::spawn(async move {
        let mut tasks = Vec::new();
        for index in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let seen = seen.clone();
            tasks.push(tokio::spawn(async move {
                let request = read_request(&mut socket).await;
                seen.lock().push(request);
                if index == 0 {
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
                        )
                        .await
                        .unwrap();
                    let partial = "data: {\"choices\":[{\"delta\":{\"reasoning\":\"I will think about Tobruk for a long time\"}}]}\n\n";
                    socket.write_all(partial.as_bytes()).await.unwrap();
                    socket.flush().await.unwrap();
                    let mut buffer = [0u8; 1];
                    let _ = tokio::time::timeout(
                        Duration::from_secs(2),
                        socket.read(&mut buffer),
                    )
                    .await;
                } else {
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
                        )
                        .await
                        .unwrap();
                    let body = format!("data: {plan}\n\ndata: [DONE]\n\n");
                    socket.write_all(body.as_bytes()).await.unwrap();
                    socket.flush().await.unwrap();
                }
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
    });

    let thoughts = Arc::new(Mutex::new(Vec::new()));
    let sink = thoughts.clone();
    let watcher: Watcher = Arc::new(move |thought| sink.lock().push(thought));
    let agent = build_watched_agent(&config(&url), Some(watcher));
    let obs = GameState::new(cna_engine::compass_scenario(), 7).observation(Side::Axis);
    let clock = TurnClock::new(Some(Duration::from_millis(400)));
    let result = agent.act_with_clock(&obs, None, None, clock).await;
    server.await.unwrap();

    assert!(matches!(result.unwrap()[..], [Action::EndTurn]));
    let requests = requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].contains("\"stream\":true"));
    assert!(requests[0].contains("seconds left to complete this turn"));
    let env_effort = std::env::var("CNA_REASONING_EFFORT")
        .ok()
        .filter(|v| !v.trim().is_empty());
    match env_effort.as_deref() {
        Some("none") => {
            assert!(requests[1].contains("\"reasoning_effort\":\"none\""));
        }
        Some(_) => assert!(requests[1].contains("\"reasoning_effort\":\"minimal\"")),
        None => assert!(!requests[1].contains("\"reasoning_effort\"")),
    }
    assert!(requests[1].contains("Time is up"));
    assert!(requests[1].contains("I will think about Tobruk for a long time"));
    let thoughts = thoughts.lock();
    assert!(thoughts.iter().any(|t| matches!(t, Thought::Forced(_))));
}

#[tokio::test]
async fn a_call_stalled_before_headers_is_still_cut_off() {
    let plan = r#"{"choices":[{"delta":{"content":"[{\"type\":\"endTurn\"}]"}}]}"#;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let server = tokio::spawn(async move {
        for index in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            seen.lock().push(request);
            if index == 0 {
                let mut buffer = [0u8; 1];
                let _ = tokio::time::timeout(
                    Duration::from_secs(2),
                    socket.read(&mut buffer),
                )
                .await;
            } else {
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                let body = format!("data: {plan}\n\ndata: [DONE]\n\n");
                socket.write_all(body.as_bytes()).await.unwrap();
                socket.flush().await.unwrap();
            }
        }
    });

    let agent = build_watched_agent(&config(&url), None);
    let obs = GameState::new(cna_engine::compass_scenario(), 7).observation(Side::Axis);
    let clock = TurnClock::new(Some(Duration::from_millis(300)));
    let result = agent.act_with_clock(&obs, None, None, clock).await;
    server.await.unwrap();
    assert!(matches!(result.unwrap()[..], [Action::EndTurn]));
    let requests = requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].contains("Time is up"));
}

#[tokio::test]
async fn a_forced_answer_with_no_plan_skips_the_turn() {
    let plan = r#"{"choices":[{"delta":{"content":"[]"}}]}"#;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        for index in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            if index == 0 {
                let partial =
                    "data: {\"choices\":[{\"delta\":{\"reasoning\":\"still thinking\"}}]}\n\n";
                socket.write_all(partial.as_bytes()).await.unwrap();
                socket.flush().await.unwrap();
                let mut buffer = [0u8; 1];
                let _ =
                    tokio::time::timeout(Duration::from_secs(2), socket.read(&mut buffer)).await;
            } else {
                let body = format!("data: {plan}\n\ndata: [DONE]\n\n");
                socket.write_all(body.as_bytes()).await.unwrap();
                socket.flush().await.unwrap();
            }
        }
    });
    let agent = build_watched_agent(&config(&url), None);
    let obs = GameState::new(cna_engine::compass_scenario(), 7).observation(Side::Axis);
    let clock = TurnClock::new(Some(Duration::from_millis(250)));
    let result = agent.act_with_clock(&obs, None, None, clock).await;
    server.await.unwrap();
    assert!(matches!(result, Err(ModelError::Timeout(_))));
}

fn config_with_effort(url: &str, effort: &str) -> AgentConfig {
    AgentConfig {
        reasoning_effort: Some(effort.to_string()),
        ..config(url)
    }
}

fn anthropic_config(url: &str) -> AgentConfig {
    AgentConfig {
        provider: Provider::Anthropic,
        name: "limited-claude".to_string(),
        model: "claude-haiku-5-5".to_string(),
        base_url: Some(url.to_string()),
        api_key: Some("key".to_string()),
        ..AgentConfig::mock("limited-claude")
    }
}

#[tokio::test]
async fn a_forced_400_for_reasoning_effort_retries_without_the_field() {
    let plan = r#"{"choices":[{"delta":{"content":"[{\"type\":\"endTurn\"}]"}}]}"#;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let server = tokio::spawn(async move {
        for index in 0..3 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            seen.lock().push(request);
            match index {
                0 => {
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
                        )
                        .await
                        .unwrap();
                    socket
                        .write_all(
                            b"data: {\"choices\":[{\"delta\":{\"reasoning\":\"thinking\"}}]}\n\n",
                        )
                        .await
                        .unwrap();
                    socket.flush().await.unwrap();
                    let mut buffer = [0u8; 1];
                    let _ = socket.read(&mut buffer).await;
                }
                1 => {
                    let body = r#"{"error":{"message":"unsupported reasoning_effort: minimal"}}"#;
                    let response = format!(
                        "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    socket.write_all(response.as_bytes()).await.unwrap();
                }
                _ => {
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
                        )
                        .await
                        .unwrap();
                    let body = format!("data: {plan}\n\ndata: [DONE]\n\n");
                    socket.write_all(body.as_bytes()).await.unwrap();
                    socket.flush().await.unwrap();
                }
            }
        }
    });

    let agent = build_watched_agent(&config_with_effort(&url, "high"), None);
    let obs = GameState::new(cna_engine::compass_scenario(), 7).observation(Side::Axis);
    let clock = TurnClock::new(Some(Duration::from_millis(300)));
    let result = agent.act_with_clock(&obs, None, None, clock).await;
    server.await.unwrap();
    assert!(matches!(result.unwrap()[..], [Action::EndTurn]));
    let requests = requests.lock();
    assert_eq!(requests.len(), 3);
    assert!(requests[1].contains("\"reasoning_effort\":\"minimal\""));
    assert!(!requests[2].contains("\"reasoning_effort\""));
}

#[tokio::test]
async fn a_complete_partial_reply_is_used_when_the_call_times_out() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = read_request(&mut socket).await;
        seen.lock().push(request);
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let partial =
            "data: {\"choices\":[{\"delta\":{\"content\":\"[{\\\"type\\\":\\\"endTurn\\\"}]\"}}]}\n\n";
        socket.write_all(partial.as_bytes()).await.unwrap();
        socket.flush().await.unwrap();
        let mut buffer = [0u8; 1];
        let _ = socket.read(&mut buffer).await;
    });

    let agent = build_watched_agent(&config(&url), None);
    let obs = GameState::new(cna_engine::compass_scenario(), 7).observation(Side::Axis);
    let clock = TurnClock::new(Some(Duration::from_millis(300)));
    let result = agent.act_with_clock(&obs, None, None, clock).await;
    server.await.unwrap();
    assert!(matches!(result.unwrap()[..], [Action::EndTurn]));
    let requests = requests.lock();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].contains("Time is up"));
}

#[tokio::test]
async fn anthropic_limited_turn_gets_summarized_thinking_and_forces_with_thinking_off() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let server = tokio::spawn(async move {
        for index in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            seen.lock().push(request);
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            if index == 0 {
                let partial = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"I will think about Tobruk for a long time\"}}\n\n";
                socket.write_all(partial.as_bytes()).await.unwrap();
                socket.flush().await.unwrap();
                let mut buffer = [0u8; 1];
                let _ = socket.read(&mut buffer).await;
            } else {
                let start = serde_json::json!({
                    "type": "message_start",
                    "message": {"usage": {"input_tokens": 10, "output_tokens": 0}}
                });
                let delta = serde_json::json!({
                    "type": "content_block_delta",
                    "delta": {"type": "text_delta", "text": "[{\"type\":\"endTurn\"}]"}
                });
                let stop = serde_json::json!({"type": "message_stop"});
                let body = format!(
                    "event: message_start\ndata: {start}\n\nevent: content_block_delta\ndata: {delta}\n\nevent: message_stop\ndata: {stop}\n\n"
                );
                socket.write_all(body.as_bytes()).await.unwrap();
                socket.flush().await.unwrap();
            }
        }
    });

    let thoughts = Arc::new(Mutex::new(Vec::new()));
    let sink = thoughts.clone();
    let watcher: Watcher = Arc::new(move |thought| sink.lock().push(thought));
    let agent = build_watched_agent(&anthropic_config(&url), Some(watcher));
    let obs = GameState::new(cna_engine::compass_scenario(), 7).observation(Side::Axis);
    let clock = TurnClock::new(Some(Duration::from_millis(300)));
    let result = agent.act_with_clock(&obs, None, None, clock).await;
    server.await.unwrap();
    assert!(matches!(result.unwrap()[..], [Action::EndTurn]));
    let requests = requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].contains("\"display\":\"summarized\""));
    assert!(requests[0].contains("\"type\":\"adaptive\""));
    assert!(requests[0].contains("\"stream\":true"));
    assert!(requests[1].contains("\"type\":\"disabled\""));
    assert!(requests[1].contains("\"effort\":\"low\""));
    assert!(requests[1].contains("Time is up"));
    assert!(requests[1].contains("I will think about Tobruk for a long time"));
    let thoughts = thoughts.lock();
    assert!(thoughts.iter().any(|t| matches!(t, Thought::Forced(_))));
    assert!(thoughts
        .iter()
        .any(|t| matches!(t, Thought::Done { usage: None, .. })));
}

struct ForcedDecisionAgent {
    name: String,
}

#[async_trait]
impl Agent for ForcedDecisionAgent {
    fn name(&self) -> &str {
        &self.name
    }

    async fn act(
        &self,
        _obs: &Observation,
        _feedback: Option<&ActionError>,
    ) -> Result<Vec<Action>, ModelError> {
        Ok(vec![Action::EndTurn])
    }

    async fn act_with_clock(
        &self,
        _obs: &Observation,
        _feedback: Option<&ActionError>,
        _context: Option<&str>,
        clock: TurnClock,
    ) -> Result<Vec<Action>, ModelError> {
        if clock.take_forced() {
            clock.mark_forced_plan();
        }
        Ok(vec![Action::EndTurn])
    }

    async fn chat(&self, _system: &str, _user: &str) -> Result<String, ModelError> {
        Ok(String::new())
    }
}

#[tokio::test]
async fn a_forced_plan_marks_the_decision_and_record() {
    let state = GameState::new(cna_engine::compass_scenario(), 7);
    let allied: Arc<dyn Agent> = Arc::new(ForcedDecisionAgent {
        name: "allied".to_string(),
    });
    let axis: Arc<dyn Agent> = Arc::new(ForcedDecisionAgent {
        name: "axis".to_string(),
    });
    let result = run_streaming_with_time_limit(
        state,
        allied,
        axis,
        &[],
        None,
        Some(Duration::from_secs(1)),
        |_, _| {},
        |_| {},
    )
    .await;
    assert!(!result.decisions.is_empty());
    assert!(result.decisions[0].forced);
    assert!(result
        .decisions
        .iter()
        .filter(|decision| decision.implicit)
        .all(|decision| !decision.forced));
    let record = result.into_record(
        cna_models::Participant::named("allied"),
        cna_models::Participant::named("axis"),
    );
    let json = serde_json::to_value(&record).unwrap();
    assert_eq!(json["decisions"][0]["forced"], true);
}
