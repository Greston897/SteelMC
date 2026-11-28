//! Conversations-API — `org.bukkit.conversations`.
//! Линейный диалог с игроком в чате: `ConversationFactory` + `Prompt` + `ValidatingPrompt`.
//! Paper почти не менял, Steel повторяет 1:1 но async-free и без утечек.

use std::sync::Arc;

pub trait Prompt: Send + Sync + 'static {
    fn prompt_text(&self) -> String;
    fn accepts_input(&self, input: &str) -> bool { let _ = input; true }
    fn handle_input(&self, input: &str) -> PromptResult;
}

#[derive(Debug, Clone)]
pub enum PromptResult {
    Next(Arc<dyn Prompt>),
    End(Option<String>),
}

pub struct StringPrompt<F>
where F: Fn(&str) -> PromptResult + Send + Sync + 'static
{
    text: String,
    handler: F,
}

impl<F> StringPrompt<F> where F: Fn(&str) -> PromptResult + Send + Sync + 'static {
    pub fn new(text: impl Into<String>, handler: F) -> Self { Self { text: text.into(), handler } }
}

impl<F> Prompt for StringPrompt<F> where F: Fn(&str) -> PromptResult + Send + Sync + 'static {
    fn prompt_text(&self) -> String { self.text.clone() }
    fn handle_input(&self, input: &str) -> PromptResult { (self.handler)(input) }
}

/// Контекст разговора — хранит сессию, как `ConversationContext`.
#[derive(Debug, Clone, Default)]
pub struct ConversationContext {
    pub player: Option<uuid::Uuid>,
    pub session_data: rustc_hash::FxHashMap<String, String>,
}

impl ConversationContext {
    pub fn set(&mut self, k: impl Into<String>, v: impl Into<String>) { self.session_data.insert(k.into(), v.into()); }
    pub fn get(&self, k: &str) -> Option<&String> { self.session_data.get(k) }
}

/// Активный разговор.
pub struct Conversation {
    pub player: uuid::Uuid,
    pub current: Arc<dyn Prompt>,
    pub context: ConversationContext,
    pub abandoned: bool,
}

impl Conversation {
    pub fn new(player: uuid::Uuid, first: Arc<dyn Prompt>) -> Self {
        Self { player, current: first, context: ConversationContext { player: Some(player), ..Default::default() }, abandoned: false }
    }
    pub fn accept(&mut self, input: &str) -> bool {
        match self.current.handle_input(input) {
            PromptResult::Next(next) => { self.current = next; true },
            PromptResult::End(_) => { self.abandoned = true; true },
        }
    }
    pub fn is_abandoned(&self) -> bool { self.abandoned }
}

/// Фабрика — как `ConversationFactory` в Bukkit.
pub struct ConversationFactory {
    modal: bool,
    local_echo: bool,
    timeout: Option<std::time::Duration>,
}

impl Default for ConversationFactory { fn default() -> Self { Self::new() } }
impl ConversationFactory {
    pub fn new() -> Self { Self { modal: true, local_echo: true, timeout: None } }
    pub fn with_modality(mut self, modal: bool) -> Self { self.modal = modal; self }
    pub fn with_local_echo(mut self, echo: bool) -> Self { self.local_echo = echo; self }
    pub fn with_timeout(mut self, d: std::time::Duration) -> Self { self.timeout = Some(d); self }
    pub fn build_conversation(&self, player: uuid::Uuid, first: Arc<dyn Prompt>) -> Conversation {
        Conversation::new(player, first)
    }
}
