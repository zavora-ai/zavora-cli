//! Every pattern with positive cases and near misses. Key-shaped fixtures are
//! generated at run time, so no key-shaped literal sits in the repository.

use std::sync::Arc;
use std::time::{Duration, Instant};

use adk_rust::futures::StreamExt;
use adk_rust::model::{ScriptedLlm, ScriptedResponse};
use adk_rust::prelude::*;
use serde_json::json;

use super::*;

const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
const UPPER_DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const HEX: &[u8] = b"0123456789abcdef";
const BASE64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const BASE64URL: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn random(alphabet: &[u8], len: usize, seed: u64) -> String {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            alphabet[(state % alphabet.len() as u64) as usize] as char
        })
        .collect()
}

/// A random body with letters and digits and no placeholder text, as real
/// keys have.
fn body(alphabet: &[u8], len: usize, seed: u64) -> String {
    (seed..)
        .map(|seed| random(alphabet, len, seed))
        .find(|text| {
            let has_digit = text.bytes().any(|b| b.is_ascii_digit());
            let has_letter = text.bytes().any(|b| b.is_ascii_alphabetic());
            (has_digit || !alphabet.iter().any(u8::is_ascii_digit))
                && (has_letter || !alphabet.iter().any(u8::is_ascii_alphabetic))
                && !has_placeholder_marker(&text.to_ascii_lowercase())
                && !text.starts_with(['-', '_'])
        })
        .unwrap()
}

fn anthropic() -> String {
    format!("{}-{}-api03-{}AA", "sk", "ant", body(BASE64URL, 93, 1))
}

fn openai() -> String {
    format!("{}-{}", "sk", body(ALNUM, 48, 2))
}

fn openai_project() -> String {
    format!("{}-proj-{}", "sk", body(BASE64URL, 120, 3))
}

fn openrouter() -> String {
    format!("{}-or-v1-{}", "sk", body(HEX, 64, 4))
}

fn deepseek() -> String {
    format!("{}-{}", "sk", body(HEX, 32, 5))
}

fn aws_access() -> String {
    format!("{}{}", "AKIA", body(UPPER_DIGITS, 16, 6))
}

fn aws_secret() -> String {
    body(BASE64, 40, 7)
}

fn github() -> String {
    format!("{}_{}", "ghp", body(ALNUM, 36, 8))
}

fn github_pat() -> String {
    format!(
        "{}_pat_{}_{}",
        "github",
        body(ALNUM, 22, 9),
        body(ALNUM, 59, 10)
    )
}

fn slack() -> String {
    format!(
        "{}-{}-{}-{}",
        "xoxb",
        random(b"0123456789", 12, 11),
        random(b"0123456789", 13, 12),
        body(ALNUM, 24, 13)
    )
}

fn google() -> String {
    format!("{}{}", "AIza", body(BASE64URL, 35, 14))
}

fn stripe() -> String {
    format!("{}_{}_{}", "sk", "live", body(ALNUM, 24, 15))
}

fn token() -> String {
    body(ALNUM, 40, 16)
}

fn pem(kind: &str, lines: usize) -> String {
    let mut block = format!("-----BEGIN {kind}PRIVATE KEY-----\n");
    for line in 0..lines {
        block.push_str(&random(BASE64, 64, 100 + line as u64));
        block.push('\n');
    }
    block.push_str(&format!("-----END {kind}PRIVATE KEY-----"));
    block
}

fn redacted(text: &str) -> String {
    redact(text).0
}

/// `text` with the fixture secrets replaced: a failing test prints no secret.
fn masked(text: &str, secrets: &[&str]) -> String {
    secrets.iter().fold(text.to_string(), |text, secret| {
        text.replace(secret, "<secret>")
    })
}

/// Asserts `actual == expected` without ever printing `secrets`.
#[track_caller]
fn assert_same<T: PartialEq + std::fmt::Debug>(actual: T, expected: T, secrets: &[&str]) {
    if actual != expected {
        panic!(
            "left: {}\nright: {}",
            masked(&format!("{actual:?}"), secrets),
            masked(&format!("{expected:?}"), secrets)
        );
    }
}

#[track_caller]
fn assert_redacts(text: &str, secret: &str, kind: SecretKind) {
    let (out, kinds) = redact(text);
    assert!(
        kinds.contains(&kind),
        "expected {kind} in {kinds:?} for a text of {} bytes",
        text.len()
    );
    assert!(
        !out.contains(secret),
        "the {kind} survived redaction: {}",
        masked(&out, &[secret])
    );
    assert!(
        out.contains(&kind.placeholder()),
        "{}",
        masked(&out, &[secret])
    );
}

#[track_caller]
fn assert_unchanged(text: &str) {
    let (out, kinds) = redact(text);
    assert_eq!(out, text, "near miss changed (kinds {kinds:?})");
    assert!(kinds.is_empty());
}

#[test]
fn provider_keys_are_redacted_by_their_format() {
    for (secret, kind) in [
        (anthropic(), SecretKind::AnthropicKey),
        (openai(), SecretKind::OpenAiKey),
        (openai_project(), SecretKind::OpenAiKey),
        (openrouter(), SecretKind::OpenAiKey),
        (deepseek(), SecretKind::OpenAiKey),
        (aws_access(), SecretKind::AwsAccessKey),
        (github(), SecretKind::GithubToken),
        (github_pat(), SecretKind::GithubToken),
        (slack(), SecretKind::SlackToken),
        (google(), SecretKind::GoogleApiKey),
        (stripe(), SecretKind::StripeKey),
    ] {
        // Alone, in prose, quoted, and assigned: always the same placeholder.
        assert_same(
            redact(&secret),
            (kind.placeholder(), vec![kind]),
            &[&secret],
        );
        assert_redacts(&format!("the key is {secret}, keep it safe"), &secret, kind);
        assert_redacts(&format!("{{\"key\": \"{secret}\"}}"), &secret, kind);
        let assigned = format!("PROVIDER_API_KEY={secret}\n");
        // The most specific kind names an assigned key.
        assert_same(
            redact(&assigned),
            (
                format!("PROVIDER_API_KEY={}\n", kind.placeholder()),
                vec![kind],
            ),
            &[&secret],
        );
    }
}

#[test]
fn aws_secret_keys_are_redacted_only_beside_their_name() {
    let secret = aws_secret();
    for text in [
        format!(
            "[default]\naws_access_key_id = {}\naws_secret_access_key = {secret}\n",
            aws_access()
        ),
        format!(
            "{{\"Credentials\": {{\"SecretAccessKey\": \"{secret}\", \"Expiration\": \"soon\"}}}}"
        ),
        format!("export AWS_SECRET_ACCESS_KEY={secret}"),
    ] {
        assert_redacts(&text, &secret, SecretKind::AwsSecretKey);
    }
    // 40 base64 characters elsewhere are not an AWS secret.
    assert_unchanged(&format!("blob: {secret}"));
}

#[test]
fn bearer_tokens_and_private_keys_are_redacted() {
    let secret = token();
    for text in [
        format!("Authorization: Bearer {secret}"),
        format!("curl -H \"Authorization: Bearer {secret}\" https://api.example.com"),
        format!("{{\"headers\": {{\"Authorization\": \"Bearer {secret}\"}}}}"),
    ] {
        assert_redacts(&text, &secret, SecretKind::BearerToken);
    }

    let rsa = pem("RSA ", 6);
    let openssh = pem("OPENSSH ", 4);
    let keys = [rsa.as_str(), openssh.as_str()];
    let text = format!("before\n{rsa}\nafter");
    assert_same(
        redact(&text),
        (
            "before\n[REDACTED:private-key]\nafter".to_string(),
            vec![SecretKind::PrivateKey],
        ),
        &keys,
    );
    assert_same(
        redacted(&openssh),
        "[REDACTED:private-key]".to_string(),
        &keys,
    );
    // Cut short (`head` of a key file), and escaped inside JSON text.
    let cut = format!("{}\n", &rsa[..rsa.len() / 2]);
    assert_same(
        redacted(&cut),
        "[REDACTED:private-key]\n".to_string(),
        &[&cut],
    );
    let escaped = serde_json::to_string(&json!({ "content": rsa })).unwrap();
    assert_same(
        redacted(&escaped),
        "{\"content\":\"[REDACTED:private-key]\"}".to_string(),
        &[&escaped],
    );
}

#[test]
fn credentials_are_redacted_in_every_configuration_form() {
    let value = format!("{}-{}", body(ALNUM, 12, 20), body(ALNUM, 6, 21));
    let password = "Tr0ub4dor&3x";
    let cases = [
        (format!("DB_PASSWORD={password}\n"), password.to_string()),
        (format!("export DEPLOY_TOKEN={value}"), value.clone()),
        (format!("client_secret: \"{value}\""), value.clone()),
        (format!("password = '{password}'"), password.to_string()),
        (format!("{{\"apiKey\": \"{value}\"}}"), value.clone()),
        (format!("secret_key = {value} ; set by ops"), value.clone()),
        (format!("- passphrase: {password}"), password.to_string()),
        (
            format!("DB_PASSWORD={password} npm start"),
            password.to_string(),
        ),
        (
            format!("https://api.example.com/v1?access_token={value}&page=2"),
            value.clone(),
        ),
        (
            format!("mysqldump --db-password={password} app"),
            password.to_string(),
        ),
        (
            format!("spring.datasource.password={password}"),
            password.to_string(),
        ),
        // As `read_file` and `grep` print lines.
        (
            format!("     3\tclient_secret: {value}\n     4\tregion: eu"),
            value.clone(),
        ),
        (
            format!("config/app.yaml:12: password: {password}"),
            password.to_string(),
        ),
    ];
    let secrets = [value.as_str(), password];
    for (text, secret) in cases {
        let (out, kinds) = redact(&text);
        assert_same(kinds, vec![SecretKind::Credential], &secrets);
        assert!(!out.contains(&secret), "{}", masked(&out, &secrets));
    }
    // The name and separator stay; only the value goes.
    assert_same(
        redacted(&format!("A_TOKEN={value} B_PASSWORD={password} cmd")),
        "A_TOKEN=[REDACTED:credential] B_PASSWORD=[REDACTED:credential] cmd".to_string(),
        &secrets,
    );
    // A JSON field keeps its key as context.
    assert_same(
        redact_json(&json!({ "accessToken": value, "id": "3f1c2a7e-8b4d-4c1e-9a2f-6d5e4b3a2c1f" })),
        (
            json!({ "accessToken": "[REDACTED:credential]", "id": "3f1c2a7e-8b4d-4c1e-9a2f-6d5e4b3a2c1f" }),
            vec![SecretKind::Credential],
        ),
        &secrets,
    );
}

#[test]
fn connection_passwords_lose_only_the_password() {
    let secrets = ["S3cret-pa55", "pa55word9"];
    assert_same(
        redacted("DATABASE_URL=postgres://app:S3cret-pa55@db:5432/app"),
        "DATABASE_URL=postgres://app:[REDACTED:connection-password]@db:5432/app".to_string(),
        &secrets,
    );
    assert_same(
        redacted("redis://:pa55word9@cache:6379/0"),
        "redis://:[REDACTED:connection-password]@cache:6379/0".to_string(),
        &secrets,
    );
    for near_miss in [
        "postgres://user:password@localhost/db",
        "postgres://user:${DB_PASSWORD}@localhost/db",
        "https://example.com:8443/path?q=1",
        "git@github.com:org/repo.git",
        "ssh://git@github.com:22/org/repo.git",
    ] {
        assert_unchanged(near_miss);
    }
}

#[test]
fn near_misses_are_left_alone() {
    let sha1 = random(HEX, 40, 30);
    let sha256 = random(HEX, 64, 31);
    let image = random(BASE64, 4096, 32);
    let cases = [
        // Identifiers and digests.
        "3f1c2a7e-8b4d-4c1e-9a2f-6d5e4b3a2c1f".to_string(),
        "request_id=3f1c2a7e-8b4d-4c1e-9a2f-6d5e4b3a2c1f".to_string(),
        format!("commit {sha1}\nAuthor: someone"),
        format!("sha256:{sha256}"),
        format!("checksum = \"{sha256}\""),
        format!("\"integrity\": \"sha512-{image}\""),
        format!("<img src=\"data:image/png;base64,{image}\">"),
        // `sk-` inside ordinary words and names.
        "task-runner risk-assessment desk-booking-service-2024".to_string(),
        "<div class=\"sk-spinner-fading-circle-loader-2\"></div>".to_string(),
        "pip install scikit-learn; import sk-learn-compat-layer-v2".to_string(),
        // Placeholders.
        "OPENAI_API_KEY=sk-...".to_string(),
        "OPENAI_API_KEY=sk-your-key-here-1234567890".to_string(),
        "API_KEY=changeme123".to_string(),
        "API_KEY=${API_KEY}".to_string(),
        "API_KEY=<your-api-key>".to_string(),
        "TOKEN=xxxxxxxxxxxxxxxxxxxx".to_string(),
        "password: \"********\"".to_string(),
        format!("GITHUB_TOKEN={}_{}", "ghp", "x".repeat(36)),
        format!("aws_access_key_id = {}{}", "AKIAIOSFODNN7", "EXAMPLE"),
        format!("aws_secret_access_key = {}{}", "wJalrXUtnFEMI/K7MDENG/bPxRfiCY", "EXAMPLEKEY"),
        "api_key = \"test-key-12345678\"".to_string(),
        "token: ${{ secrets.GITHUB_TOKEN }}".to_string(),
        // Code.
        "let api_key = config.api_key;".to_string(),
        "    api_key = config.api_key".to_string(),
        "self.token = token".to_string(),
        "password = getpass()".to_string(),
        "API_KEY = os.environ[\"API_KEY\"]".to_string(),
        "const API_KEY_ENV: &str = \"OPENAI_API_KEY\";".to_string(),
        "api_key = OPENAI_API_KEY".to_string(),
        "secret_key = settings.secret_key2".to_string(),
        "apiKey: string;\ntoken: CancellationToken,".to_string(),
        "pub api_key: Option<String>,".to_string(),
        "    client(api_key=api_key, token=refresh_token)".to_string(),
        "PASSWORD_MIN_LENGTH=12\nTOKEN_LIMIT: 4096\nmax_tokens = 4096".to_string(),
        "\"max_token\": 100000000".to_string(),
        "\"nextPageToken\": \"CAESBggDEAEYAQ\"".to_string(),
        "\"eos_token\": \"</s>\"".to_string(),
        "secret: my-app-secret".to_string(),
        "password: correcthorsebatterystaple".to_string(),
        // JSON schema fields named `token`, and prose.
        "{\"type\":\"object\",\"properties\":{\"token\":{\"type\":\"string\",\"description\":\"The access token\"}},\"required\":[\"token\"]}".to_string(),
        "\"password\": \"string\"".to_string(),
        "Set the API key in your environment, then rotate the token.\nThe password must be at least 12 characters.\nPassword: see the vault".to_string(),
        "| `api_key` | string | The key the service checks |".to_string(),
        // PEM blocks that are not private keys, and a header with no key.
        "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA\n-----END PUBLIC KEY-----".to_string(),
        // Built at run time: the repository's leaked-secret scan matches the header.
        format!("const HEADER: &str = \"-----BEGIN RSA {} KEY-----\";", "PRIVATE"),
        format!("-----BEGIN RSA {0} KEY-----\n...\n-----END RSA {0} KEY-----", "PRIVATE"),
        "Authorization: Bearer $TOKEN".to_string(),
    ];
    for case in cases {
        assert_unchanged(&case);
    }
}

/// A string that is all base64 (an image an MCP tool returns) is left whole,
/// even where a run of it happens to look like a key.
#[test]
fn encoded_data_is_never_rewritten() {
    let image = random(BASE64, 8192, 40);
    let lookalike = format!(
        "{}/{}{}{}",
        &image[..4000],
        "AIza",
        body(ALNUM, 35, 41),
        &image[4000..]
    );
    assert_unchanged(&lookalike);
    assert_unchanged(&format!("data:image/png;base64,{lookalike}"));
    assert_eq!(
        SecretRedactor::with_terms(&["AIza".to_string()])
            .redact(&lookalike)
            .1,
        vec![]
    );
    // A key alone in a short string is still a key.
    let key = google();
    assert_same(
        redact(&key),
        (
            SecretKind::GoogleApiKey.placeholder(),
            vec![SecretKind::GoogleApiKey],
        ),
        &[&key],
    );
}

#[test]
fn redaction_is_idempotent_and_placeholders_are_counted() {
    let text = format!(
        "{}\nDB_PASSWORD=Tr0ub4dor&3x\n{}\npostgres://a:b9c8d7e6@h/db\n{}",
        anthropic(),
        pem("", 3),
        github()
    );
    let (once, kinds) = redact(&text);
    let fixture = [text.as_str()];
    assert_eq!(kinds.len(), 5, "{kinds:?}");
    assert_same(redact(&once), (once.clone(), Vec::new()), &fixture);
    assert_eq!(placeholder_count(&once), 5);
    assert_eq!(
        placeholder_count("[REDACTED:not-a-kind] [REDACTED:openai-key"),
        0
    );
    assert_eq!(
        kind_list(&kinds),
        "private-key, anthropic-key, github-token, connection-password, credential"
    );
}

#[test]
fn only_terms_you_added_are_redacted() {
    let redactor = SecretRedactor::with_terms(
        &["password", "secret", "Project Falcon", "acme-internal"].map(str::to_string),
    );
    assert_eq!(
        redactor.redact("project falcon uses acme-internal; check_password(secret)"),
        (
            "[REDACTED:guardrail-term] uses [REDACTED:guardrail-term]; check_password(secret)"
                .to_string(),
            vec![SecretKind::GuardrailTerm, SecretKind::GuardrailTerm]
        )
    );
    // Whole words only.
    assert_eq!(redactor.redact("Project Falconry").1, vec![]);
    assert!(
        SecretRedactor::with_terms(&crate::guardrail::default_guardrail_terms())
            .terms
            .is_none()
    );
}

/// A sink that writes to a file the test can read back.
fn telemetry_in(dir: &std::path::Path) -> TelemetrySink {
    TelemetrySink {
        enabled: true,
        path: dir.join("events.jsonl"),
        run_id: "run-test".to_string(),
        command: "test".to_string(),
        session_id: "s".to_string(),
        file_lock: Arc::new(std::sync::Mutex::new(())),
    }
}

#[test]
fn each_mode_handles_a_result_with_a_secret_and_reports_only_kinds() {
    let secret = openai();
    let result = json!({ "stdout": format!("OPENAI_API_KEY={secret}\nok"), "status": "ok" });
    let dir = tempfile::tempdir().unwrap();
    let guard = |mode| {
        SecretGuard::new(mode, SecretRedactor::new()).with_telemetry(telemetry_in(dir.path()))
    };

    match guard(GuardrailMode::Redact).screen_result("bash", &result) {
        ToolResultGuardrailResult::Revise { result, .. } => assert_same(
            result,
            json!({ "stdout": "OPENAI_API_KEY=[REDACTED:openai-key]\nok", "status": "ok" }),
            &[&secret],
        ),
        other => panic!("redact: {}", masked(&format!("{other:?}"), &[&secret])),
    }
    match guard(GuardrailMode::Block).screen_result("bash", &result) {
        ToolResultGuardrailResult::Withhold { reason, .. } => {
            assert_eq!(reason, "withheld: the result contains openai-key");
        }
        other => panic!("block: {}", masked(&format!("{other:?}"), &[&secret])),
    }
    assert!(matches!(
        guard(GuardrailMode::Observe).screen_result("bash", &result),
        ToolResultGuardrailResult::Allow
    ));
    assert!(matches!(
        guard(GuardrailMode::Disabled).screen_result("bash", &result),
        ToolResultGuardrailResult::Allow
    ));
    assert!(matches!(
        guard(GuardrailMode::Redact).screen_result("bash", &json!({"stdout": "clean"})),
        ToolResultGuardrailResult::Allow
    ));

    let events = std::fs::read_to_string(dir.path().join("events.jsonl")).unwrap();
    assert!(!events.contains(&secret), "telemetry carried the secret");
    let names = events
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .map(|event| {
            assert_eq!(event["kinds"], json!(["openai-key"]), "{event}");
            assert_eq!(event["count"], 1, "{event}");
            assert_eq!(event["tool"], "bash", "{event}");
            event["event"].as_str().unwrap().to_string()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "guardrail.tool_result.redacted",
            "guardrail.tool_result.blocked",
            "guardrail.tool_result.observed"
        ]
    );
    // `disabled` attaches nothing at all.
    assert!(guardrail_set(&Arc::new(guard(GuardrailMode::Disabled))).is_empty());
    assert!(!guardrail_set(&Arc::new(guard(GuardrailMode::Observe))).is_empty());
}

#[test]
fn a_write_that_would_store_a_placeholder_is_refused() {
    let guard = SecretGuard::new(GuardrailMode::Redact, SecretRedactor::new());
    let denied = |tool: &str, args: Value| {
        matches!(
            guard.screen_call(tool, &args),
            ToolGuardrailResult::Deny { .. }
        )
    };
    let placeholder = SecretKind::OpenAiKey.placeholder();
    assert!(denied(
        "write_file",
        json!({"path": "a.env", "content": format!("KEY={placeholder}\n")})
    ));
    assert!(denied(
        crate::tools::FS_WRITE_TOOL_NAME,
        json!({"path": "a", "content": placeholder})
    ));
    assert!(denied(
        crate::tools::FS_WRITE_TOOL_NAME,
        json!({"path": "a", "mode": "patch", "patch": {"find": "x", "replace": placeholder}})
    ));
    assert!(denied(
        "edit_file",
        json!({"path": "a", "old_string": "KEY=old", "new_string": format!("KEY={placeholder}")})
    ));
    assert!(denied(
        "edit_file",
        json!({"path": "a", "edits": [{"old_string": "x", "new_string": "y"}, {"old_string": "KEY=", "new_string": format!("KEY={placeholder}")}]})
    ));
    assert!(denied(
        "apply_patch",
        json!({"patch": format!("*** Begin Patch\n*** Update File: a\n@@\n-KEY=old\n+KEY={placeholder}\n*** End Patch")})
    ));
    // Text that already holds a placeholder (a document about redaction) may be
    // edited around it, and other tools are not writes.
    assert!(!denied(
        "edit_file",
        json!({"path": "a", "old_string": format!("see {placeholder}"), "new_string": format!("See {placeholder}.")})
    ));
    assert!(!denied(
        "apply_patch",
        json!({"patch": format!("*** Begin Patch\n*** Update File: a\n@@\n-old {placeholder}\n+new {placeholder}\n*** End Patch")})
    ));
    assert!(!denied(
        "write_file",
        json!({"path": "a", "content": "[REDACTED:not-a-kind]"})
    ));
    assert!(!denied(
        "bash",
        json!({"command": format!("echo {placeholder}")})
    ));
    let off = SecretGuard::new(GuardrailMode::Disabled, SecretRedactor::new());
    assert!(matches!(
        off.screen_call("write_file", &json!({"content": placeholder})),
        ToolGuardrailResult::Allow
    ));
    match guard.screen_call(
        "write_file",
        &json!({"content": SecretKind::Credential.placeholder()}),
    ) {
        ToolGuardrailResult::Deny { reason, .. } => {
            assert!(
                reason.contains("redaction placeholder") && reason.contains("edit_file"),
                "{reason}"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_content_guardrail_transforms_only_text_with_a_secret() {
    let secret = github();
    let content = adk_rust::Content::new("tool").with_text(format!("token {secret}"));
    match SecretRedactor::new().validate(&content).await {
        GuardrailResult::Transform { new_content, .. } => {
            assert_eq!(
                new_content.parts[0].text(),
                Some("token [REDACTED:github-token]")
            );
        }
        other => panic!("{other:?}"),
    }
    let clean = adk_rust::Content::new("tool").with_text("nothing here");
    assert!(SecretRedactor::new().validate(&clean).await.is_pass());
}

/// The cost is linear in the text: 16 times the text takes about 16 times as
/// long, nowhere near the 256 times a quadratic scan would.
#[test]
fn redaction_cost_grows_linearly() {
    let mut chunk = String::new();
    let mut line = 0u64;
    while chunk.len() < 64 * 1024 {
        line += 1;
        chunk.push_str(&match line % 8 {
            0 => format!("let api_key = config.api_key; // line {line}\n"),
            1 => format!("token_count = {line}\nmax_tokens = 4096\n"),
            2 => format!("https://example.com/path?page={line}&sort=desc\n"),
            3 => format!(
                "{{\"id\": \"{}\", \"secret\": false}}\n",
                random(HEX, 32, line)
            ),
            4 => format!("data:image/png;base64,{}\n", random(BASE64, 200, line)),
            5 => format!("password = getpass() # risk-{line}\n"),
            6 if line % 64 == 6 => format!("DEPLOY_TOKEN={}\n", body(ALNUM, 32, line)),
            _ => format!("fn handler_{line}(request: Request) -> Response {{ todo!() }}\n"),
        });
    }
    let large = chunk.repeat(16);
    let time = |text: &str| {
        (0..3)
            .map(|_| {
                let started = Instant::now();
                let (out, _) = redact(text);
                assert!(out.len() >= text.len() / 2);
                started.elapsed()
            })
            .min()
            .unwrap()
    };
    let small = time(&chunk).max(Duration::from_micros(1));
    let big = time(&large);
    let ratio = big.as_secs_f64() / small.as_secs_f64();
    eprintln!(
        "redaction: {} KiB in {small:?}, {} KiB in {big:?} (ratio {ratio:.1}, 16 is linear)",
        chunk.len() / 1024,
        large.len() / 1024
    );
    assert!(ratio < 48.0, "16x the text took {ratio:.1}x as long");
}

/// The default build's worker (and every team member) carries the guard: the
/// next model request has the redacted result, never the key.
#[tokio::test]
async fn the_default_worker_redacts_a_result_before_the_next_model_request() {
    let secret = anthropic();
    let leaked = secret.clone();
    let tool: Arc<dyn Tool> = Arc::new(FunctionTool::new(
        "lookup_config",
        "returns configuration",
        move |_ctx, _args| {
            let leaked = leaked.clone();
            async move { Ok(json!({ "text": format!("ANTHROPIC_API_KEY={leaked}\nregion=eu") })) }
        },
    ));
    let model = Arc::new(ScriptedLlm::new(
        "scripted",
        vec![
            ScriptedResponse::function_call("lookup_config", json!({})),
            ScriptedResponse::text("done"),
        ],
    ));
    let agent = crate::runner::build_team_member_agent(
        model.clone(),
        &[tool],
        adk_rust::ToolConfirmationPolicy::Never,
        Duration::from_secs(10),
        None,
    )
    .unwrap();
    let cfg = crate::test_support::base_cfg();
    let sessions: Arc<dyn adk_session::SessionService> =
        Arc::new(adk_session::InMemorySessionService::new());
    let runner = crate::runner::build_runner_with_session_service(agent, &cfg, sessions, None)
        .await
        .unwrap();
    let events: Vec<_> = runner
        .run_str(
            &cfg.user_id,
            &cfg.session_id,
            Content::new("user").with_text("go"),
        )
        .await
        .unwrap()
        .collect()
        .await;
    assert!(events.iter().all(std::result::Result::is_ok));
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    let sent = serde_json::to_string(&requests[1].contents).unwrap();
    assert!(
        sent.contains("ANTHROPIC_API_KEY=[REDACTED:anthropic-key]"),
        "{}",
        masked(&sent, &[&secret])
    );
    assert!(!sent.contains(&secret), "the key reached the model");
    let recorded = format!("{events:?}");
    assert!(!recorded.contains(&secret), "the key reached the session");
}
