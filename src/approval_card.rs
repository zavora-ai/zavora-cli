//! The approval card: how a person at this terminal answers a held call.
//!
//! The governed path decides every call; when it holds one for a person, the
//! surface's prompter (`crate::governed::prompter`) puts it on this card. The
//! Workspace (TUI) installs a bridge and draws the card as a modal; classic chat
//! asks on stderr and reads stdin.
//!
//! | Key | Answer |
//! |---|---|
//! | `y` | Approve this call once |
//! | `t` | Approve, and remember the offered rule for this session |
//! | `a` | Approve, and remember the offered rule for every session |
//! | `e` | Approve with edited arguments |
//! | `n` | Deny |
//!
//! No card shows a secret: the detail is redacted, and `e` is offered only for
//! arguments that hold none. Nothing here decides a call by itself; a run with
//! nobody at the terminal never reaches the card.

use std::io::{self, Write};
use std::sync::Mutex;

use crate::theme::{BOLD, DIM, GREEN, RESET};

/// A person's answer to one card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// `y`: approve this call once.
    AllowOnce,
    /// `t`: approve and remember for this session.
    TrustSession,
    /// `n`: deny.
    Deny,
    /// `a`: approve and remember for every session.
    RememberUser,
    /// `e`: approve with edited arguments.
    EditArgs,
}

/// A person's answer: the decision, and the arguments they edited for
/// [`ApprovalDecision::EditArgs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalAnswer {
    pub decision: ApprovalDecision,
    pub edited_args: Option<String>,
}

impl From<ApprovalDecision> for ApprovalAnswer {
    fn from(decision: ApprovalDecision) -> Self {
        Self {
            decision,
            edited_args: None,
        }
    }
}

/// The answers a card offers beyond yes, no and trust.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CardOptions {
    /// `a`: remember for every session (a standing rule).
    pub remember: bool,
    /// `e`: the call's arguments as JSON, for the person to edit.
    pub edit_args: Option<String>,
    /// Show the whole detail, line by line (a plan), instead of a summary.
    pub full_detail: bool,
}

/// One card the Workspace draws.
pub struct ApprovalRequest {
    pub agent: String,
    pub tool: String,
    pub detail: String,
    pub options: CardOptions,
    pub response: tokio::sync::oneshot::Sender<ApprovalAnswer>,
}

static APPROVAL_SENDER: Mutex<Option<tokio::sync::mpsc::UnboundedSender<ApprovalRequest>>> =
    Mutex::new(None);

/// Routes every card of this process to the Workspace until
/// [`clear_approval_bridge`].
pub fn install_approval_bridge() -> tokio::sync::mpsc::UnboundedReceiver<ApprovalRequest> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    *APPROVAL_SENDER.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
    rx
}

/// Cards go back to the classic prompt.
pub fn clear_approval_bridge() {
    *APPROVAL_SENDER.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Asks a person about one call: the Workspace card, else the classic prompt.
///
/// Every card passes here, so no card shows a secret: the detail is redacted,
/// and `e` is offered only for arguments that hold none. Callers decide first
/// whether anyone is there to ask.
pub async fn ask_person_card(
    agent: &str,
    action: &str,
    detail: &str,
    options: CardOptions,
) -> ApprovalAnswer {
    let (mut detail, mut kinds) = crate::guardrail::secrets::redact(detail);
    let mut options = options;
    if let Some(args) = &options.edit_args {
        let (_, found) = crate::guardrail::secrets::redact(args);
        if !found.is_empty() {
            options.edit_args = None;
            kinds.extend(found);
        }
    }
    if !kinds.is_empty() {
        detail.push_str(&format!(
            "\n{}",
            crate::guardrail::secrets::card_note(&kinds)
        ));
    }
    let detail = detail.as_str();
    let approval_sender = {
        APPROVAL_SENDER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    };
    if let Some(sender) = approval_sender {
        let (response_tx, response_rx) = tokio::sync::oneshot::channel();
        if sender
            .send(ApprovalRequest {
                agent: agent.to_string(),
                tool: action.to_string(),
                detail: detail.to_string(),
                options,
                response: response_tx,
            })
            .is_err()
        {
            return ApprovalDecision::Deny.into();
        }
        return response_rx
            .await
            .unwrap_or_else(|_| ApprovalDecision::Deny.into());
    }

    // The classic chat's spinner draws on stderr and would overwrite the card.
    crate::theme::pause_spinner();
    let answer: ApprovalAnswer = async {
        let mut keys = format!("{GREEN}y{DIM}/{GREEN}n{DIM}/{GREEN}t{DIM}");
        if options.remember {
            keys.push_str(&format!("/{GREEN}a{DIM}"));
        }
        if options.edit_args.is_some() {
            keys.push_str(&format!("/{GREEN}e{DIM}"));
        }
        eprintln!("{DIM}Allow {action} for {agent}? [{keys}]:{RESET}");
        eprintln!("{DIM}{detail}{RESET}");
        if options.remember || options.edit_args.is_some() {
            eprintln!(
                "{DIM}y once · t this session · a every session · e edit the arguments · n deny{RESET}"
            );
        }
        eprint!("{BOLD}> {RESET}");
        let _ = io::stderr().flush();
        let Some(answer) = read_stdin_line().await else {
            return ApprovalDecision::Deny.into();
        };
        match answer.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => ApprovalDecision::AllowOnce.into(),
            "t" | "trust" => ApprovalDecision::TrustSession.into(),
            "a" | "always" if options.remember => ApprovalDecision::RememberUser.into(),
            "e" | "edit" => match &options.edit_args {
                Some(args) => {
                    eprintln!("{DIM}Current arguments: {args}{RESET}");
                    eprint!("{BOLD}new arguments (JSON)> {RESET}");
                    let _ = io::stderr().flush();
                    match read_stdin_line().await {
                        Some(edited) if !edited.trim().is_empty() => ApprovalAnswer {
                            decision: ApprovalDecision::EditArgs,
                            edited_args: Some(edited.trim().to_string()),
                        },
                        _ => ApprovalDecision::Deny.into(),
                    }
                }
                None => ApprovalDecision::Deny.into(),
            },
            _ => ApprovalDecision::Deny.into(),
        }
    }
    .await;
    crate::theme::resume_spinner();
    answer
}

async fn read_stdin_line() -> Option<String> {
    tokio::task::spawn_blocking(|| {
        let mut buf = String::new();
        io::stdin().read_line(&mut buf).map(|_| buf)
    })
    .await
    .ok()?
    .ok()
}
