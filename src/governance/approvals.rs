//! Who answers a call the governed path holds for approval.
//!
//! `authorize_tool_call` asks the run's `ToolConfirmationHandler` about two
//! kinds of held call: one a permission rule asks about (`always_ask`,
//! `require_confirm_tool`), and one an agent-level confirmation policy holds,
//! such as a governed team relationship. This handler answers both, through
//! the same Workspace card, classic prompt and headless refusal the
//! confirmation wrapper uses.

use std::sync::Arc;

use adk_rust::{
    PolicyDecision, ToolApproval, ToolConfirmationDecision, ToolConfirmationRequest,
    ToolPolicyRequest,
};

use super::rules::PermissionPolicy;
use crate::tool_policy::ToolPattern;
use crate::tools::confirming::{self, ApprovalDecision};

/// Answers held calls for every surface of this process.
#[derive(Debug)]
pub struct ApprovalHandler {
    policy: Arc<PermissionPolicy>,
    /// `--approve-tool`, `ZAVORA_APPROVE_TOOL` and profile `approve_tool`.
    approve_tools: Vec<ToolPattern>,
    /// `--always-approve`; `None` reads the process setting at decision time.
    always_approve: Option<bool>,
    /// Whether a person can be asked; `None` reads the process's headless
    /// setting at decision time.
    person: Option<bool>,
}

impl ApprovalHandler {
    pub fn new(policy: Arc<PermissionPolicy>, approve_tools: &[String]) -> Self {
        Self {
            policy,
            approve_tools: approve_tools
                .iter()
                .map(|pattern| pattern.trim())
                .filter(|pattern| !pattern.is_empty())
                .map(|pattern| ToolPattern(pattern.to_string()))
                .collect(),
            always_approve: None,
            person: None,
        }
    }

    /// Never asks a person: `mcp serve`, where the client is not one.
    #[must_use]
    pub fn without_person(mut self) -> Self {
        self.person = Some(false);
        self
    }

    fn can_ask(&self) -> bool {
        self.person.unwrap_or_else(|| !confirming::headless_mode())
    }

    /// Fixes `--always-approve` instead of reading the process setting.
    #[must_use]
    pub fn with_always_approve(mut self, enabled: bool) -> Self {
        self.always_approve = Some(enabled);
        self
    }

    fn always_approve(&self) -> bool {
        self.always_approve
            .unwrap_or_else(confirming::always_approve_enabled)
    }

    /// The configured tool name and the permission rule's reason, when a
    /// permission rule (rather than an agent's confirmation policy) holds it.
    fn rule_hold(&self, request: &ToolConfirmationRequest) -> Option<(String, String)> {
        let policy_request = ToolPolicyRequest::new(&request.tool_name, request.args.clone());
        match self.policy.decide(&policy_request) {
            PolicyDecision::RequireApproval { reason } => Some((
                self.policy.canonical_name(&request.tool_name).to_string(),
                reason,
            )),
            PolicyDecision::Allow | PolicyDecision::Deny { .. } => None,
        }
    }
}

/// The acting agent's short name, for the approval card.
fn agent_label(request: &ToolConfirmationRequest) -> String {
    request
        .acting
        .as_ref()
        .map(|acting| acting.agent.id.to_string())
        .and_then(|id| id.rsplit('/').next().map(str::to_string))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "agent".to_string())
}

#[adk_rust::async_trait]
impl adk_rust::ToolConfirmationHandler for ApprovalHandler {
    async fn decide(
        &self,
        request: &ToolConfirmationRequest,
    ) -> adk_rust::Result<ToolConfirmationDecision> {
        Ok(self.decide_approval(request).await?.decision)
    }

    async fn decide_approval(
        &self,
        request: &ToolConfirmationRequest,
    ) -> adk_rust::Result<ToolApproval> {
        let agent = agent_label(request);
        let Some((tool, reason)) = self.rule_hold(request) else {
            // A governed team relationship or another agent-level confirmation:
            // unchanged from before the governed path took over the rules.
            let detail = format!(
                "Governed team relationship `{}` with arguments {}",
                request.tool_name, request.args
            );
            let decision =
                confirming::confirm_runtime_action("team", &request.tool_name, &detail).await;
            return Ok(match decision {
                ApprovalDecision::AllowOnce | ApprovalDecision::TrustSession => {
                    ToolApproval::approve()
                }
                ApprovalDecision::Deny => ToolApproval::deny(),
            });
        };

        let content = confirming::policy_content(&tool, &request.args);
        let approved_by_flag = self.always_approve()
            || self
                .approve_tools
                .iter()
                .any(|pattern| pattern.matches(&tool, content.as_deref()));
        // An ask rule asks every time: session trust does not answer it, and an
        // answer of "trust" approves this call only.
        let can_ask = self.can_ask();
        let decision = if approved_by_flag {
            ApprovalDecision::AllowOnce
        } else if !can_ask {
            ApprovalDecision::Deny
        } else {
            let detail = format!(
                "{reason} (this approval covers this call only)\n{}",
                crate::text::truncate(&request.args.to_string(), 300, "…")
            );
            confirming::ask_person(&agent, &tool, &detail).await
        };
        Ok(match decision {
            ApprovalDecision::AllowOnce | ApprovalDecision::TrustSession => {
                if let Some(id) = request.function_call_id.as_deref() {
                    confirming::record_upstream_approval(id);
                }
                ToolApproval::approve()
            }
            ApprovalDecision::Deny if !can_ask => ToolApproval::deny().with_message(format!(
                "{reason}, and this run has no one to ask (headless, server, or MCP serve \
                     mode); start it with --approve-tool {tool} or --always-approve"
            )),
            ApprovalDecision::Deny => ToolApproval::deny().with_message(reason),
        })
    }
}
