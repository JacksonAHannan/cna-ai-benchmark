//! OpenAI (and any OpenAI-compatible) chat-completions agent.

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

pub struct OpenAiAgent {
    name: String,
    model: String,
    base_url: String,
    api_key: String,
    temperature: f32,
    json_mode: bool,
    max_tokens: Option<u32>,
    reasoning_effort: Option<String>,
    headers: std::collections::HashMap<String, String>,
    client: reqwest::Client,
    watcher: Option<Watcher>,
}

impl OpenAiAgent {
    pub fn new(config: &AgentConfig) -> Self {
        let base_url = config
            .base_url
            .clone()
            .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
        let api_key = config
            .api_key
            .clone()
            .unwrap_or_else(|| std::env::var("OPENAI_API_KEY").unwrap_or_default());
        let mut headers = config.headers.clone();
        if base_url.to_ascii_lowercase().contains("opencode.ai")
            && !headers
                .keys()
                .any(|key| key.eq_ignore_ascii_case("x-opencode-session"))
        {
            headers.insert(
                "x-opencode-session".to_string(),
                opencode_session_header(&config.name),
            );
        }
        OpenAiAgent {
            name: config.name.clone(),
            model: config.model.clone(),
            base_url,
            api_key,
            temperature: config.temperature,
            json_mode: config.json_mode.unwrap_or(false),
            max_tokens: config.max_tokens,
            reasoning_effort: config.reasoning_effort.clone().or_else(|| {
                std::env::var("CNA_REASONING_EFFORT")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            }),
            headers,
            // A hung socket is worse than a failed call: the run looks alive and
            // produces nothing. Fail the call and let the engine skip the turn.
            client: reqwest::Client::builder()
                .timeout(http_timeout())
                .connect_timeout(connect_timeout())
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            watcher: None,
        }
    }

    /// Stream plans to `watcher`. A stream shows it is alive, so the timeout
    /// then limits each silence and long reasoning is never cut off.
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

    /// Pass on one choice, or one piece of it, and add it to `answer`.
    fn hear(&self, choice: &serde_json::Value, message: &serde_json::Value, answer: &mut Answer) {
        let text = |key: &str| message[key].as_str().filter(|t| !t.is_empty());
        // Gateways name the field differently, and some send both.
        if let Some(thinking) = text("reasoning_content").or_else(|| text("reasoning")) {
            self.tell(Thought::Thinking(thinking.to_string()));
            answer.thinking.push_str(thinking);
        }
        if let Some(reply) = text("content") {
            self.tell(Thought::Reply(reply.to_string()));
            answer.reply.push_str(reply);
        }
        answer.cut |= choice["finish_reason"] == "length";
    }
}

/// Which reasoning effort a request should carry.
#[derive(Clone, Copy)]
enum EffortMode {
    Configured,
    Forced,
    Omit,
}

/// What came back from one call.
#[derive(Default)]
struct Answer {
    thinking: String,
    reply: String,
    /// It ran into the token limit.
    cut: bool,
}

impl Answer {
    fn plan(&self) -> Result<Vec<Action>, ModelError> {
        crate::adapter::parse_plan(&self.reply).map_err(|error| {
            if self.cut {
                ModelError::Parse("the answer hit the token limit before the plan was finished".to_string())
            } else if self.reply.trim().is_empty() {
                ModelError::Parse("the answer had no plan in it".to_string())
            } else {
                error
            }
        })
    }
}

fn usable_plan(answer: &Answer) -> Option<Vec<Action>> {
    let plan = answer.plan().ok()?;
    if plan.is_empty() {
        None
    } else {
        Some(plan)
    }
}

fn reasoning_effort_rejected(error: &ModelError) -> bool {
    matches!(error, ModelError::Api(message)
        if message.contains("400") && message.contains("reasoning_effort"))
}

fn forced_effort(configured: Option<&str>) -> Option<&'static str> {
    match configured {
        Some("none") => Some("none"),
        Some(_) => Some("minimal"),
        None => None,
    }
}

/// JSON mode only allows an object, so the plan needs a wrapper there.
const JSON_MODE_DOC: &str = "\n\nOUTPUT FORMAT: send one JSON object with the plan inside it: {\"actions\":[<action>, ...]}. This replaces the JSON array described above.";

/// How much of its own reasoning a model gets back, in bytes. The end is kept:
/// that is where it settles on a plan.
const NOTES_LIMIT: usize = 60_000;

/// The end of `text`, at most `limit` bytes, starting on a whole character.
fn tail(text: &str, limit: usize) -> &str {
    let mut start = text.len().saturating_sub(limit);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

fn opencode_session_header(name: &str) -> String {
    let mut slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    slug = slug.trim_matches('-').to_string();
    if slug.len() > 80 {
        slug.truncate(80);
    }
    if slug.is_empty() {
        slug = "player".to_string();
    }
    format!("cna-{slug}")
}

#[async_trait]
impl Agent for OpenAiAgent {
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
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ]
        });
        if let Ok(path) = std::env::var("CNA_DUMP_REQ") {
            let _ = std::fs::write(&path, serde_json::to_vec_pretty(&body).unwrap_or_default());
        }
        if std::env::var("CNA_DEBUG_REQ").is_ok() {
            eprintln!(
                "cna-bench: request to {} body {} bytes",
                self.base_url,
                serde_json::to_vec(&body).map(|b| b.len()).unwrap_or(0)
            );
        }
        // A gateway that closes an idle keep-alive connection turns into a
        // transport error on the next request. One retry on a fresh connection is
        // the difference between an occasional stalled turn and a stalled game.
        let mut attempt = 0;
        let resp = loop {
            attempt += 1;
            let mut request = self
                .client
                .post(format!("{}/chat/completions", self.base_url.trim_end_matches('/')))
                .bearer_auth(&self.api_key);
            for (name, value) in &self.headers {
                request = request.header(name.as_str(), value.as_str());
            }
            match request.json(&body).send().await {
                Ok(response) => break response,
                Err(error) if attempt < 2 && error.is_connect() => {
                    eprintln!("cna-bench: transport error, retrying on a new connection: {error}");
                }
                Err(error) if attempt < 2 && error.is_request() => {
                    eprintln!("cna-bench: request error, retrying: {error}");
                }
                Err(error) => return Err(ModelError::Http(error.to_string())),
            }
        };
        let status = resp.status();
        let text = resp.text().await.map_err(|e| ModelError::Http(e.to_string()))?;
        if !status.is_success() {
            return Err(ModelError::Api(format!("{status}: {text}")));
        }
        let v: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| ModelError::Parse(e.to_string()))?;
        let content = v["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| ModelError::Parse("no assistant content".to_string()))?;
        Ok(content.to_string())
    }
}

impl OpenAiAgent {
    fn system_prompt(&self) -> String {
        let mut system = ACTION_SCHEMA_DOC.to_string();
        if self.json_mode {
            system.push_str(JSON_MODE_DOC);
        }
        system
    }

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
            prompt: shown_prompt(&self.system_prompt(), &prompt),
        });
        let mut answer = Answer::default();
        if let Err(error) = self
            .complete(&prompt, Some(clock), None, &mut answer, EffortMode::Configured)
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
        let error = match plan {
            Err(error) if !answer.thinking.trim().is_empty() => error,
            plan => return plan,
        };
        // The thinking is done and only the answer went wrong, so hand the
        // reasoning back instead of paying for it again.
        self.tell(Thought::Failed(error.to_string()));
        if clock.expired() {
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
        let notes = tail(&answer.thinking, NOTES_LIMIT);
        let retry_prompt = build_user_prompt_with_time(&obs_json, feedback, context, clock.remaining());
        let retry = format!(
            "{retry_prompt}\n\n## Your reasoning so far this week\n{notes}\n\nYou have already thought this through, but your answer could not be used: {error}. Do not start over. Send the plan you settled on now, as JSON in the format described above."
        );
        self.tell(Thought::Asked {
            turn: obs.turn,
            prompt: shown_prompt(&self.system_prompt(), &retry),
        });
        let mut retry_answer = Answer::default();
        if let Err(error) = self
            .complete(&retry, Some(clock), None, &mut retry_answer, EffortMode::Configured)
            .await
        {
            if let Some(plan) = usable_plan(&retry_answer) {
                return Ok(plan);
            }
            return match error {
                ModelError::Timeout(_) => {
                    let thinking = if retry_answer.thinking.trim().is_empty() {
                        answer.thinking.as_str()
                    } else {
                        retry_answer.thinking.as_str()
                    };
                    let reply = if retry_answer.reply.trim().is_empty() {
                        answer.reply.as_str()
                    } else {
                        retry_answer.reply.as_str()
                    };
                    self.force_plan(obs.turn, &base, Some(thinking), Some(reply), clock)
                        .await
                }
                other => Err(other),
            };
        }
        let retry_plan = retry_answer.plan();
        if clock.expired() && !matches!(&retry_plan, Ok(actions) if !actions.is_empty()) {
            if let Err(error) = &retry_plan {
                self.tell(Thought::Failed(error.to_string()));
            }
            let thinking = if retry_answer.thinking.trim().is_empty() {
                answer.thinking.as_str()
            } else {
                retry_answer.thinking.as_str()
            };
            let reply = if retry_answer.reply.trim().is_empty() {
                answer.reply.as_str()
            } else {
                retry_answer.reply.as_str()
            };
            return self
                .force_plan(obs.turn, &base, Some(thinking), Some(reply), clock)
                .await;
        }
        retry_plan
    }

    /// One call to the model under the turn's clock, or a short hard limit for a
    /// forced decision.
    async fn complete(
        &self,
        prompt: &str,
        clock: Option<&TurnClock>,
        hard_limit: Option<Duration>,
        answer: &mut Answer,
        effort_mode: EffortMode,
    ) -> Result<(), ModelError> {
        let started = std::time::Instant::now();
        let mut usage = None;
        let outcome = match hard_limit {
            Some(limit) => match tokio::time::timeout(
                limit,
                self.send(prompt, answer, &mut usage, clock, effort_mode),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Err(ModelError::Timeout(
                    "the forced decision ran out of time".to_string(),
                )),
            },
            None => {
                self.send(prompt, answer, &mut usage, clock, effort_mode)
                    .await
            }
        };
        self.tell(Thought::Done {
            usage: if outcome.is_ok() { usage } else { None },
            ms: started.elapsed().as_millis() as u64,
        });
        outcome
    }

    /// The one short follow-up after the turn's time is up.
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
            forced.push_str("\n\n## Your reasoning so far this turn\n");
            forced.push_str(tail(notes, NOTES_LIMIT));
        }
        if let Some(answer) = reply.map(str::trim).filter(|text| !text.is_empty()) {
            forced.push_str("\n\n## Your answer so far this turn\n");
            forced.push_str(tail(answer, NOTES_LIMIT));
        }
        self.tell(Thought::Asked {
            turn,
            prompt: shown_prompt(&self.system_prompt(), &forced),
        });
        self.tell(Thought::Forced(
            "Time limit reached; asking for the plan now.".to_string(),
        ));
        let deadline = std::time::Instant::now() + FORCED_PLAN_TIMEOUT;
        let mut answer = Answer::default();
        let mut outcome = self
            .complete(
                &forced,
                None,
                Some(FORCED_PLAN_TIMEOUT),
                &mut answer,
                EffortMode::Forced,
            )
            .await;
        if matches!(&outcome, Err(error) if reasoning_effort_rejected(error)) {
            let left = deadline
                .checked_duration_since(std::time::Instant::now())
                .filter(|left| !left.is_zero());
            match left {
                Some(left) => {
                    let mut retried = Answer::default();
                    outcome = self
                        .complete(&forced, None, Some(left), &mut retried, EffortMode::Omit)
                        .await;
                    answer = retried;
                }
                None => {
                    outcome = Err(ModelError::Timeout(
                        "the forced decision ran out of time".to_string(),
                    ));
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

    /// Fill in the call's token usage as it arrives; the caller reports it only
    /// when the call completes.
    async fn send(
        &self,
        prompt: &str,
        answer: &mut Answer,
        usage: &mut Option<Usage>,
        clock: Option<&TurnClock>,
        effort_mode: EffortMode,
    ) -> Result<(), ModelError> {
        let mut body = json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": self.system_prompt()},
                {"role": "user", "content": prompt},
            ]
        });
        if let Some(limit) = self.max_tokens {
            body["max_tokens"] = json!(limit);
        }
        // A forced call lowers an effort the player configured so the quick answer
        // is not spent thinking; a player with `none` keeps it. A player with no
        // effort configured gets no field at all, because non-reasoning models
        // and some gateways reject `reasoning_effort`.
        let effort = match effort_mode {
            EffortMode::Configured => self.reasoning_effort.clone(),
            EffortMode::Forced => {
                forced_effort(self.reasoning_effort.as_deref()).map(str::to_string)
            }
            EffortMode::Omit => None,
        };
        if let Some(effort) = effort {
            body["reasoning_effort"] = json!(effort);
        }
        if self.json_mode {
            body["response_format"] = json!({"type": "json_object"});
        }
        // gpt-5.x reasoning models reject temperature=0; only send when non-zero.
        if self.temperature > 0.0 {
            body["temperature"] = json!(self.temperature);
        }

        let stream = self.watcher.is_some() || clock.is_some_and(TurnClock::is_limited);
        if stream {
            body["stream"] = json!(true);
            body["stream_options"] = json!({"include_usage": true});
        }

        if let Ok(path) = std::env::var("CNA_DUMP_REQ") {
            let _ = std::fs::write(&path, serde_json::to_vec_pretty(&body).unwrap_or_default());
        }
        if std::env::var("CNA_DEBUG_REQ").is_ok() {
            eprintln!(
                "cna-bench: request to {} body {} bytes",
                self.base_url,
                serde_json::to_vec(&body).map(|b| b.len()).unwrap_or(0)
            );
        }
        // A gateway that closes an idle keep-alive connection turns into a
        // transport error on the next request. One retry on a fresh connection is
        // the difference between an occasional stalled turn and a stalled game.
        let mut attempt = 0;
        let resp = loop {
            attempt += 1;
            let mut request = self
                .client
                .post(format!("{}/chat/completions", self.base_url.trim_end_matches('/')))
                .bearer_auth(&self.api_key);
            for (name, value) in &self.headers {
                request = request.header(name.as_str(), value.as_str());
            }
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
                    eprintln!("cna-bench: transport error, retrying on a new connection: {error}");
                    self.tell(Thought::Retrying(error.to_string()));
                }
                Err(error) if attempt < 2 && error.is_request() => {
                    eprintln!("cna-bench: request error, retrying: {error}");
                    self.tell(Thought::Retrying(error.to_string()));
                }
                Err(error) => return Err(ModelError::Http(error.to_string())),
            }
        };

        let status = resp.status();
        if std::env::var("CNA_DEBUG_REQ").is_ok() {
            eprintln!("cna-bench: response {status}");
        }
        if status.is_success() && is_event_stream(&resp) {
            let read = async {
                read_events(resp, |event| {
                    let choice = &event["choices"][0];
                    self.hear(choice, &choice["delta"], answer);
                    // Counts are running totals, so the last one stands.
                    *usage = Usage::from_openai(&event["usage"]).or(*usage);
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
        if std::env::var("CNA_DEBUG_REQ").is_ok() {
            eprintln!("cna-bench: body {} bytes", text.len());
        }
        if !status.is_success() {
            return Err(ModelError::Api(format!("{status}: {text}")));
        }

        let v: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| ModelError::Parse(e.to_string()))?;
        *usage = Usage::from_openai(&v["usage"]);
        let choice = &v["choices"][0];
        self.hear(choice, &choice["message"], answer);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::Provider;

    fn config(base_url: &str) -> AgentConfig {
        AgentConfig {
            provider: Provider::OpenAiCompatible,
            name: "glm-5.3-flash".to_string(),
            model: "glm-5.3-flash".to_string(),
            base_url: Some(base_url.to_string()),
            api_key: Some("key".to_string()),
            temperature: 0.0,
            max_tokens: None,
            json_mode: None,
            reasoning_effort: None,
            headers: std::collections::HashMap::new(),
        }
    }

    #[test]
    fn opencode_requests_get_a_session_header() {
        let agent = OpenAiAgent::new(&config("https://opencode.ai/zen/go/v1"));
        assert_eq!(
            agent.headers.get("x-opencode-session").map(String::as_str),
            Some("cna-glm-5.3-flash")
        );
    }

    #[test]
    fn explicit_opencode_session_header_is_kept() {
        let mut config = config("https://opencode.ai/zen/go/v1");
        config
            .headers
            .insert("x-opencode-session".to_string(), "custom".to_string());
        let agent = OpenAiAgent::new(&config);
        assert_eq!(
            agent.headers.get("x-opencode-session").map(String::as_str),
            Some("custom")
        );
    }

    #[test]
    fn other_gateways_do_not_get_an_opencode_header() {
        let agent = OpenAiAgent::new(&config("https://api.openai.com/v1"));
        assert!(!agent.headers.contains_key("x-opencode-session"));
    }

    #[test]
    fn a_long_text_keeps_its_end_on_a_whole_character() {
        assert_eq!(tail("abc", 10), "abc");
        assert_eq!(tail("aéb", 2), "b");
    }

    #[test]
    fn forced_effort_keeps_none_and_omits_an_unset_effort() {
        assert_eq!(forced_effort(None), None);
        assert_eq!(forced_effort(Some("none")), Some("none"));
        assert_eq!(forced_effort(Some("high")), Some("minimal"));
    }
}
