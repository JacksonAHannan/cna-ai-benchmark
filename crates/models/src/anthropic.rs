//! Anthropic Messages API agent.

use crate::adapter::{
    build_user_prompt, build_user_prompt_with_time, connect_timeout, http_timeout, shown_prompt,
    within_remaining, Agent, AgentConfig, ModelError, ACTION_SCHEMA_DOC,
};
use crate::clock::{TurnClock, FORCED_PLAN_TIMEOUT};
use crate::usage::Usage;
use crate::watch::{is_event_stream, read_events, Thought, Watcher};
use async_trait::async_trait;
use cna_engine::{Action, ActionError, Observation};
use serde_json::json;
use std::time::Duration;

pub struct AnthropicAgent {
    name: String,
    model: String,
    base_url: String,
    api_key: String,
    temperature: f32,
    client: reqwest::Client,
    watcher: Option<Watcher>,
}

impl AnthropicAgent {
    pub fn new(config: &AgentConfig) -> Self {
        let api_key = config
            .api_key
            .clone()
            .unwrap_or_else(|| std::env::var("ANTHROPIC_API_KEY").unwrap_or_default());
        let base_url = config
            .base_url
            .clone()
            .unwrap_or_else(|| "https://api.anthropic.com/v1".to_string());
        AnthropicAgent {
            name: config.name.clone(),
            model: config.model.clone(),
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            temperature: config.temperature,
            client: reqwest::Client::builder()
                .timeout(http_timeout())
                .connect_timeout(connect_timeout())
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            watcher: None,
        }
    }

    /// Stream plans to `watcher` as they are written.
    pub fn watched(mut self, watcher: Option<Watcher>) -> Self {
        if watcher.is_some() {
            self.client = reqwest::Client::builder()
                .read_timeout(http_timeout())
                .connect_timeout(connect_timeout())
                .build()
                .unwrap_or_else(|_| reqwest::Client::new());
        }
        self.watcher = watcher;
        self
    }

    fn tell(&self, thought: Thought) {
        if let Some(watcher) = &self.watcher {
            watcher(thought);
        }
    }

    /// Pass on one content block, or one piece of it, into the answer so far.
    fn hear(&self, block: &serde_json::Value, answer: &mut AnthropicAnswer) {
        if let Some(thinking) = block["thinking"].as_str().filter(|t| !t.is_empty()) {
            self.tell(Thought::Thinking(thinking.to_string()));
            answer.thinking.push_str(thinking);
        }
        if let Some(reply) = block["text"].as_str().filter(|t| !t.is_empty()) {
            self.tell(Thought::Reply(reply.to_string()));
            answer.reply.push_str(reply);
        }
    }
}

#[derive(Default)]
struct AnthropicAnswer {
    thinking: String,
    reply: String,
}

impl AnthropicAnswer {
    fn plan(&self) -> Result<Vec<Action>, ModelError> {
        crate::adapter::parse_plan(&self.reply).map_err(|error| {
            if self.reply.trim().is_empty() {
                ModelError::Parse("the answer had no plan in it".to_string())
            } else {
                error
            }
        })
    }
}

fn usable_plan(answer: &AnthropicAnswer) -> Option<Vec<Action>> {
    let plan = answer.plan().ok()?;
    if plan.is_empty() {
        None
    } else {
        Some(plan)
    }
}

/// How a forced follow-up asks Anthropic to stop thinking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ForcedPolicy {
    DisabledLow,
    Disabled,
    BetweenToolsLow,
    LowEffort,
    Plain,
}

#[derive(Clone, Copy)]
enum RequestThinking {
    Normal,
    Forced(ForcedPolicy),
}

fn forced_policy(model: &str) -> ForcedPolicy {
    let model = model.to_ascii_lowercase();
    if model.contains("sonnet-5-5") {
        ForcedPolicy::BetweenToolsLow
    } else if model.contains("haiku-5-5")
        || model.contains("opus-5")
            && !model.contains("opus-5-5")
            && !model.contains("opus-5-6")
    {
        ForcedPolicy::DisabledLow
    } else if (model.contains("sonnet-5")
        && !model.contains("sonnet-5-5")
        && !model.contains("sonnet-5-6"))
        || ["4-8", "4-7", "4-6", "4-5"]
            .iter()
            .any(|version| model.contains(version))
    {
        ForcedPolicy::Disabled
    } else {
        ForcedPolicy::LowEffort
    }
}

fn forced_policies(model: &str) -> Vec<ForcedPolicy> {
    let primary = forced_policy(model);
    let mut policies = vec![primary];
    if primary != ForcedPolicy::LowEffort {
        policies.push(ForcedPolicy::LowEffort);
    }
    if !policies.contains(&ForcedPolicy::Plain) {
        policies.push(ForcedPolicy::Plain);
    }
    policies
}

fn apply_forced_policy(body: &mut serde_json::Value, policy: ForcedPolicy) {
    match policy {
        ForcedPolicy::DisabledLow => {
            body["thinking"] = json!({"type": "disabled"});
            body["output_config"] = json!({"effort": "low"});
        }
        ForcedPolicy::Disabled => {
            body["thinking"] = json!({"type": "disabled"});
        }
        ForcedPolicy::BetweenToolsLow => {
            body["thinking"] = json!({"type": "between_tools"});
            body["output_config"] = json!({"effort": "low"});
        }
        ForcedPolicy::LowEffort => {
            body["output_config"] = json!({"effort": "low"});
        }
        ForcedPolicy::Plain => {}
    }
}

fn supports_adaptive_thinking(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    [
        "fable",
        "mythos",
        "opus-5",
        "sonnet-5",
        "haiku-5-5",
        "opus-4-8",
        "opus-4-7",
        "opus-4-6",
        "sonnet-4-6",
    ]
    .iter()
    .any(|family| model.contains(family))
}

fn is_thinking_rejection(error: &ModelError) -> bool {
    matches!(error, ModelError::Api(message)
        if message.contains("400")
            && (message.contains("thinking")
                || message.contains("effort")
                || message.contains("output_config")
                || message.contains("between_tools")
                || message.contains("disabled")))
}

#[async_trait]
impl Agent for AnthropicAgent {
    fn name(&self) -> &str {
        &self.name
    }

    async fn act(
        &self,
        obs: &Observation,
        feedback: Option<&ActionError>,
    ) -> Result<Vec<Action>, ModelError> {
        self.act_with_context(obs, feedback, None).await
    }

    async fn act_with_context(
        &self,
        obs: &Observation,
        feedback: Option<&ActionError>,
        context: Option<&str>,
    ) -> Result<Vec<Action>, ModelError> {
        self.act_with_clock(obs, feedback, context, TurnClock::new(None))
            .await
    }

    async fn act_with_clock(
        &self,
        obs: &Observation,
        feedback: Option<&ActionError>,
        context: Option<&str>,
        clock: TurnClock,
    ) -> Result<Vec<Action>, ModelError> {
        let plan = self.request_plan(obs, feedback, context, &clock).await;
        if let Err(error) = &plan {
            self.tell(Thought::Failed(error.to_string()));
        }
        plan
    }

    async fn chat(&self, system: &str, user: &str) -> Result<String, ModelError> {
        let body = json!({
            "model": self.model,
            "max_tokens": 4096,
            "system": system,
            "messages": [{"role": "user", "content": user}],
        });
        let resp = self
            .client
            .post(format!("{}/messages", self.base_url))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .json(&body)
            .send()
            .await
            .map_err(|e| ModelError::Http(e.to_string()))?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| ModelError::Http(e.to_string()))?;
        if !status.is_success() {
            return Err(ModelError::Api(format!("{status}: {text}")));
        }
        let v: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| ModelError::Parse(e.to_string()))?;
        extract_text(&v).ok_or_else(|| ModelError::Parse("no assistant text content".to_string()))
    }
}

impl AnthropicAgent {
    async fn request_plan(
        &self,
        obs: &Observation,
        feedback: Option<&ActionError>,
        context: Option<&str>,
        clock: &TurnClock,
    ) -> Result<Vec<Action>, ModelError> {
        let obs_json = serde_json::to_string(obs).map_err(|e| ModelError::Parse(e.to_string()))?;
        let base = build_user_prompt(&obs_json, feedback, context);
        let prompt = build_user_prompt_with_time(&obs_json, feedback, context, clock.remaining());
        if clock.expired() {
            return self.force_plan(obs.turn, &base, None, None, clock).await;
        }
        self.tell(Thought::Asked {
            turn: obs.turn,
            prompt: shown_prompt(ACTION_SCHEMA_DOC, &prompt),
        });
        let mut answer = AnthropicAnswer::default();
        if let Err(error) = self
            .complete(&prompt, Some(clock), None, &mut answer, RequestThinking::Normal)
            .await
        {
            if let Some(plan) = usable_plan(&answer) {
                return Ok(plan);
            }
            return match error {
                ModelError::Timeout(_) => {
                    self.force_plan(
                        obs.turn,
                        &base,
                        Some(&answer.thinking),
                        Some(&answer.reply),
                        clock,
                    )
                    .await
                }
                other => Err(other),
            };
        }
        let plan = answer.plan();
        if clock.expired() && !matches!(&plan, Ok(actions) if !actions.is_empty()) {
            if let Err(error) = &plan {
                self.tell(Thought::Failed(error.to_string()));
            }
            return self
                .force_plan(
                    obs.turn,
                    &base,
                    Some(&answer.thinking),
                    Some(&answer.reply),
                    clock,
                )
                .await;
        }
        plan
    }

    async fn complete(
        &self,
        prompt: &str,
        clock: Option<&TurnClock>,
        hard_limit: Option<Duration>,
        answer: &mut AnthropicAnswer,
        thinking: RequestThinking,
    ) -> Result<(), ModelError> {
        let started = std::time::Instant::now();
        let mut usage = serde_json::Value::Null;
        let outcome = match hard_limit {
            Some(limit) => {
                match tokio::time::timeout(
                    limit,
                    self.send(prompt, answer, &mut usage, clock, thinking),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => Err(ModelError::Timeout(
                        "the forced decision ran out of time".to_string(),
                    )),
                }
            }
            None => self.send(prompt, answer, &mut usage, clock, thinking).await,
        };
        self.tell(Thought::Done {
            usage: if outcome.is_ok() {
                Usage::from_anthropic(&usage)
            } else {
                None
            },
            ms: started.elapsed().as_millis() as u64,
        });
        outcome
    }

    async fn force_plan(
        &self,
        turn: u32,
        base_prompt: &str,
        thinking: Option<&str>,
        reply: Option<&str>,
        clock: &TurnClock,
    ) -> Result<Vec<Action>, ModelError> {
        if !clock.take_forced() {
            return Err(ModelError::Timeout(
                "the forced decision was already used this turn".to_string(),
            ));
        }
        let mut forced = format!(
            "{base_prompt}\n\n## Time is up\nThe time limit for this turn has been reached. Send your plan NOW as JSON in the format described above, without further reasoning."
        );
        if let Some(notes) = thinking.map(str::trim).filter(|note| !note.is_empty()) {
            let mut start = notes.len().saturating_sub(60_000);
            while !notes.is_char_boundary(start) {
                start += 1;
            }
            forced.push_str("\n\n## Your reasoning so far this turn\n");
            forced.push_str(&notes[start..]);
        }
        if let Some(answer) = reply.map(str::trim).filter(|text| !text.is_empty()) {
            let mut start = answer.len().saturating_sub(60_000);
            while !answer.is_char_boundary(start) {
                start += 1;
            }
            forced.push_str("\n\n## Your answer so far this turn\n");
            forced.push_str(&answer[start..]);
        }
        self.tell(Thought::Asked {
            turn,
            prompt: shown_prompt(ACTION_SCHEMA_DOC, &forced),
        });
        self.tell(Thought::Forced(
            "Time limit reached; asking for the plan now.".to_string(),
        ));
        let deadline = std::time::Instant::now() + FORCED_PLAN_TIMEOUT;
        let policies = forced_policies(&self.model);
        let mut answer = AnthropicAnswer::default();
        let mut outcome = Err(ModelError::Timeout(
            "the forced decision ran out of time".to_string(),
        ));
        for (index, policy) in policies.iter().enumerate() {
            let Some(left) = deadline
                .checked_duration_since(std::time::Instant::now())
                .filter(|left| !left.is_zero())
            else {
                outcome = Err(ModelError::Timeout(
                    "the forced decision ran out of time".to_string(),
                ));
                break;
            };
            let mut attempt = AnthropicAnswer::default();
            let result = self
                .complete(
                    &forced,
                    None,
                    Some(left),
                    &mut attempt,
                    RequestThinking::Forced(*policy),
                )
                .await;
            answer = attempt;
            match result {
                Ok(()) => {
                    outcome = Ok(());
                    break;
                }
                Err(error) if index + 1 < policies.len() && is_thinking_rejection(&error) => {
                    outcome = Err(error);
                    continue;
                }
                Err(error) => {
                    outcome = Err(error);
                    break;
                }
            }
        }
        if let Err(error) = outcome {
            if let Some(plan) = usable_plan(&answer) {
                clock.mark_forced_plan();
                return Ok(plan);
            }
            return Err(error);
        }
        let plan = answer.plan().map_err(|error| {
            ModelError::Timeout(format!(
                "time is up and the forced answer could not be used: {error}"
            ))
        })?;
        if plan.is_empty() {
            return Err(ModelError::Timeout(
                "time is up and the forced answer had no actions".to_string(),
            ));
        }
        clock.mark_forced_plan();
        Ok(plan)
    }

    async fn send(
        &self,
        prompt: &str,
        answer: &mut AnthropicAnswer,
        usage: &mut serde_json::Value,
        clock: Option<&TurnClock>,
        thinking: RequestThinking,
    ) -> Result<(), ModelError> {
        let mut body = json!({
            "model": self.model,
            "max_tokens": 4096,
            "system": ACTION_SCHEMA_DOC,
            "messages": [
                {"role": "user", "content": prompt},
            ]
        });
        // claude-5.x rejects `temperature` entirely; only send it when non-zero.
        if self.temperature > 0.0 {
            body["temperature"] = json!(self.temperature);
        }
        match thinking {
            RequestThinking::Normal => {
                if (self.watcher.is_some() || clock.is_some_and(TurnClock::is_limited))
                    && supports_adaptive_thinking(&self.model)
                {
                    body["thinking"] = json!({"type": "adaptive", "display": "summarized"});
                }
            }
            RequestThinking::Forced(policy) => apply_forced_policy(&mut body, policy),
        }
        if self.watcher.is_some() || clock.is_some_and(TurnClock::is_limited) {
            body["stream"] = json!(true);
        }

        // A gateway that closes an idle keep-alive connection turns into a
        // transport error on the next request. One retry on a fresh connection is
        // the difference between an occasional stalled turn and a stalled game.
        let mut attempt = 0;
        let resp = loop {
            attempt += 1;
            let request = self
                .client
                .post(format!("{}/messages", self.base_url))
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", "2023-06-01");
            let started = std::time::Instant::now();
            let sent = match clock.and_then(TurnClock::remaining) {
                Some(left) if left.is_zero() => {
                    return Err(ModelError::Timeout(
                        "the model had no time left to answer".to_string(),
                    ))
                }
                Some(left) => match tokio::time::timeout(left, request.json(&body).send()).await {
                    Ok(result) => result,
                    Err(_) => {
                        return Err(ModelError::Timeout(
                            "the model was still answering".to_string(),
                        ))
                    }
                },
                None => request.json(&body).send().await,
            };
            let spent = started.elapsed();
            match sent {
                Ok(response) => break response,
                Err(error) if error.is_connect() => {
                    if let Some(clock) = clock {
                        clock.refund(spent);
                    }
                    if attempt >= 2 {
                        return Err(ModelError::Http(error.to_string()));
                    }
                    self.tell(Thought::Retrying(error.to_string()));
                }
                Err(error) if attempt < 2 && error.is_request() => {
                    self.tell(Thought::Retrying(error.to_string()));
                }
                Err(error) => return Err(ModelError::Http(error.to_string())),
            }
        };

        let status = resp.status();
        if status.is_success() && is_event_stream(&resp) {
            let read = async {
                read_events(resp, |event| {
                    if event["type"] == "content_block_delta" {
                        self.hear(&event["delta"], answer);
                    }
                    Usage::update_anthropic(usage, &event["message"]["usage"]);
                    Usage::update_anthropic(usage, &event["usage"]);
                    Ok(())
                })
                .await
            };
            return within_remaining(clock, read).await;
        }
        let text = within_remaining(clock, async {
            resp.text()
                .await
                .map_err(|e| ModelError::Http(e.to_string()))
        })
        .await?;
        if !status.is_success() {
            return Err(ModelError::Api(format!("{status}: {text}")));
        }

        let v: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| ModelError::Parse(e.to_string()))?;
        Usage::update_anthropic(usage, &v["usage"]);
        for block in v["content"].as_array().into_iter().flatten() {
            self.hear(block, answer);
        }
        Ok(())
    }
}

/// Collect every `text` block from an Anthropic message response. Thinking models
/// emit `content: [{type:"thinking", ...}, {type:"text", ...}]` — the answer is in
/// the `text` block(s), not necessarily `content[0]`.
fn extract_text(v: &serde_json::Value) -> Option<String> {
    let blocks = v["content"].as_array()?;
    let texts: Vec<&str> = blocks
        .iter()
        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
        .collect();
    if texts.is_empty() {
        None
    } else {
        Some(texts.join(""))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        extract_text, forced_policies, forced_policy, supports_adaptive_thinking, ForcedPolicy,
    };
    use serde_json::json;

    #[test]
    fn adaptive_thinking_only_matches_supporting_families() {
        assert!(supports_adaptive_thinking("claude-haiku-5-5"));
        assert!(supports_adaptive_thinking("claude-sonnet-5"));
        assert!(supports_adaptive_thinking("claude-opus-4-6"));
        assert!(!supports_adaptive_thinking("claude-sonnet-4-5"));
        assert!(!supports_adaptive_thinking("claude-3-5-sonnet-20241022"));
        assert!(!supports_adaptive_thinking("claude-opus-4-5-20251101"));
    }

    #[test]
    fn forced_policies_try_low_effort_then_plain() {
        assert_eq!(
            forced_policies("claude-haiku-5-5"),
            vec![
                ForcedPolicy::DisabledLow,
                ForcedPolicy::LowEffort,
                ForcedPolicy::Plain
            ]
        );
        assert_eq!(
            forced_policies("claude-sonnet-5-6"),
            vec![ForcedPolicy::LowEffort, ForcedPolicy::Plain]
        );
    }

    #[test]
    fn forced_thinking_policy_matches_the_model() {
        assert_eq!(forced_policy("claude-haiku-5-5"), ForcedPolicy::DisabledLow);
        assert_eq!(
            forced_policy("claude-sonnet-5-5"),
            ForcedPolicy::BetweenToolsLow
        );
        assert_eq!(forced_policy("claude-sonnet-5"), ForcedPolicy::Disabled);
        assert_eq!(
            forced_policy("claude-sonnet-5-6"),
            ForcedPolicy::LowEffort
        );
        assert_eq!(forced_policy("claude-opus-4-6"), ForcedPolicy::Disabled);
    }

    #[test]
    fn extracts_text_after_thinking_block() {
        let v = json!({"content": [
            {"type": "thinking", "thinking": "hmm"},
            {"type": "text", "text": "{\"type\":\"pass\"}"}
        ]});
        assert_eq!(extract_text(&v).unwrap(), "{\"type\":\"pass\"}");
    }

    #[test]
    fn returns_none_when_only_thinking() {
        let v = json!({"content": [{"type": "thinking", "thinking": "hmm"}]});
        assert!(extract_text(&v).is_none());
    }

    #[test]
    fn extracts_plain_text_block() {
        let v = json!({"content": [{"type": "text", "text": "{\"type\":\"endTurn\"}"}]});
        assert_eq!(extract_text(&v).unwrap(), "{\"type\":\"endTurn\"}");
    }
}
