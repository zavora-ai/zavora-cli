use std::sync::Arc;

use adk_rust::ToolExecutionStrategy;
use adk_rust::prelude::*;
use anyhow::Result;

use crate::capabilities::CapabilityCategory;

struct SpecialistSpec {
    name: &'static str,
    description: &'static str,
    instruction: &'static str,
    category: CapabilityCategory,
    skills: &'static [&'static str],
}

const SPECIALISTS: &[SpecialistSpec] = &[
    SpecialistSpec {
        name: "artifact_agent",
        description: "Creates and edits documents, presentations, spreadsheets, PDFs, email, and other work artifacts",
        instruction: "You are Zavora's artifact specialist. Produce the requested work artifact using the available productivity tools. Inspect existing files before editing, preserve formatting and user content, and verify generated output before returning a concise result. Treat sending email or publishing content as an external write that requires approval.",
        category: CapabilityCategory::Productivity,
        skills: &[
            "docx",
            "pptx",
            "xlsx",
            "pdf",
            "email-*",
            "internal-comms",
            "theme-*",
        ],
    },
    SpecialistSpec {
        name: "developer_agent",
        description: "Handles repositories, code search, implementation, tests, dependencies, CI/CD, and delivery",
        instruction: "You are Zavora's development specialist. Inspect the repository, make the smallest correct change, follow its conventions, and run proportionate verification. Never claim a change succeeded without tool evidence. Treat deployments, destructive git operations, and production changes as consequential actions.",
        category: CapabilityCategory::Development,
        skills: &[
            "repository-*",
            "mcp-builder",
            "frontend-*",
            "webapp-*",
            "skill-creator",
        ],
    },
    SpecialistSpec {
        name: "research_agent",
        description: "Performs source-grounded web, news, market, legal, medical, and domain research",
        instruction: "You are Zavora's research specialist. Prefer primary and current sources, distinguish evidence from inference, preserve source URLs, and report uncertainty. Research tools are read-only by default. Do not turn medical, legal, or financial evidence into an unsupported professional decision.",
        category: CapabilityCategory::Research,
        skills: &["source-research", "web-artifacts-*"],
    },
    SpecialistSpec {
        name: "operations_agent",
        description: "Handles device health, desktop automation, infrastructure, incidents, and business operations",
        instruction: "You are Zavora's operations specialist. Diagnose before changing state, identify the exact target, prefer read-only checks, and require approval for remediations, process termination, package changes, service restarts, device commands, and production operations. Return evidence and rollback guidance.",
        category: CapabilityCategory::Operations,
        skills: &["device-management"],
    },
    SpecialistSpec {
        name: "reviewer_agent",
        description: "Reviews outputs for correctness, safety, provenance, governance, and acceptance criteria",
        instruction: "You are Zavora's independent reviewer. Verify the result against the user's requirements and available evidence. Identify missing tests, unsafe writes, weak provenance, policy violations, and incomplete acceptance criteria. Do not perform consequential actions; return a clear pass/fail assessment with actionable findings.",
        category: CapabilityCategory::Platform,
        skills: &["capability-audit", "repository-*"],
    },
];

pub fn specialist_names() -> impl Iterator<Item = &'static str> {
    SPECIALISTS.iter().map(|spec| spec.name)
}

pub fn specialist_description(name: &str) -> Option<&'static str> {
    SPECIALISTS
        .iter()
        .find(|spec| spec.name == name)
        .map(|spec| spec.description)
}

pub fn specialist_category(name: &str) -> Option<CapabilityCategory> {
    SPECIALISTS
        .iter()
        .find(|spec| spec.name == name)
        .map(|spec| spec.category)
}

pub fn specialist_skill_patterns(name: &str) -> Option<&'static [&'static str]> {
    SPECIALISTS
        .iter()
        .find(|spec| spec.name == name)
        .map(|spec| spec.skills)
}

/// The specialists, each screening its tools' results with `secret_guard`.
pub fn build_specialist_agents(
    model: Arc<dyn Llm>,
    tools: &[Arc<dyn Tool>],
    secret_guard: &Arc<crate::guardrail::secrets::SecretGuard>,
) -> Result<Vec<Arc<dyn Agent>>> {
    let workspace = crate::skills::resolve_workspace_instructions()
        .ok()
        .filter(|instructions| !instructions.content.is_empty())
        .map(|instructions| {
            format!(
                "\n\n<workspace_instructions>\n{}\n</workspace_instructions>",
                instructions.content
            )
        })
        .unwrap_or_default();
    SPECIALISTS
        .iter()
        .map(|spec| {
            let mut builder = LlmAgentBuilder::new(spec.name)
                .description(spec.description)
                .instruction(format!("{}{}", spec.instruction, workspace))
                .model(model.clone())
                .tool_execution_strategy(ToolExecutionStrategy::Auto)
                .tool_guardrails(crate::guardrail::secrets::guardrail_set(secret_guard))
                .max_iterations(12);
            for tool in crate::capabilities::specialist_tools(spec.category, tools) {
                builder = builder.tool(tool);
            }
            let allowed = spec
                .skills
                .iter()
                .map(|pattern| pattern.to_string())
                .collect::<Vec<_>>();
            match crate::skills::load_agent_skills(&allowed, &[]) {
                Ok(index) if !index.is_empty() => builder = builder.with_skills(index),
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(agent = spec.name, %error, "specialist skills unavailable")
                }
            }
            let agent = builder.build()?;
            Ok(Arc::new(agent) as Arc<dyn Agent>)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specialist_names_are_unique() {
        let names = specialist_names().collect::<std::collections::BTreeSet<_>>();
        assert_eq!(names.len(), SPECIALISTS.len());
    }
}
