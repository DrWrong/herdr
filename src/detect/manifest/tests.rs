use super::*;

fn osc_explain(
    agent: Agent,
    screen: &str,
    osc_title: &str,
    osc_progress: &str,
) -> DetectionExplain {
    explain_with_input(
        agent,
        DetectionInput {
            screen,
            osc_title,
            osc_progress,
        },
    )
}

// Codex is only a registry key here; behavior tests supply synthetic rules.
fn remote_manifest(version: &str, state: &str, contains: &str) -> String {
    format!(
        r#"
id = "codex"
version = "{version}"
min_engine_version = 1
updated_at = "2026-06-10T12:00:00Z"

[[rules]]
id = "test"
state = "{state}"
contains = ["{contains}"]
"#
    )
}

fn local_manifest(state: &str, contains: &str) -> String {
    format!(
        r#"
id = "codex"

[[rules]]
id = "test"
state = "{state}"
contains = ["{contains}"]
"#
    )
}

fn rules_manifest(rules: &str) -> String {
    format!(
        r#"
id = "codex"

{rules}
"#
    )
}

fn with_manifest_dirs<T>(name: &str, f: impl FnOnce() -> T) -> T {
    let _guard = crate::config::test_config_env_lock().lock().unwrap();
    let old_config = std::env::var_os("XDG_CONFIG_HOME");
    let old_state = std::env::var_os("XDG_STATE_HOME");
    let base = std::env::temp_dir().join(format!(
        "herdr-manifest-loader-{name}-{}",
        std::process::id()
    ));
    let config_dir = base.join("config");
    let state_dir = base.join("state");
    let _ = std::fs::remove_dir_all(&base);
    std::env::set_var("XDG_CONFIG_HOME", &config_dir);
    std::env::set_var("XDG_STATE_HOME", &state_dir);
    reload_manifests();
    let result = f();
    match old_config {
        Some(value) => std::env::set_var("XDG_CONFIG_HOME", value),
        None => std::env::remove_var("XDG_CONFIG_HOME"),
    }
    match old_state {
        Some(value) => std::env::set_var("XDG_STATE_HOME", value),
        None => std::env::remove_var("XDG_STATE_HOME"),
    }
    reload_manifests();
    let _ = std::fs::remove_dir_all(&base);
    result
}

fn write_remote_codex(content: &str) {
    let path = crate::detect::manifest_update::remote_manifest_path(Agent::Codex);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    reload_manifests();
}

fn write_remote_codex_without_reload(content: &str) {
    let path = crate::detect::manifest_update::remote_manifest_path(Agent::Codex);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn write_local_codex(content: &str) {
    let path = override_path(Agent::Codex).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    reload_manifests();
}

#[test]
fn known_agent_no_match_defaults_to_idle_fallback() {
    with_manifest_dirs("no-match", || {
        write_local_codex(&local_manifest("working", "active-marker"));
        let explain = explain(Agent::Codex, "unmatched-marker");

        assert_eq!(explain.state, AgentState::Idle);
        assert!(!explain.visible_idle);
        assert_eq!(
            explain.fallback_reason.as_deref(),
            Some(DEFAULT_KNOWN_AGENT_IDLE_FALLBACK)
        );
    });
}

#[test]
fn rule_semantics_apply_gates_priority_and_line_regex() {
    with_manifest_dirs("rule-semantics", || {
        write_local_codex(&rules_manifest(
            r#"
[[rules]]
id = "low_contains"
state = "idle"
priority = 1
contains = ["match"]

[[rules]]
id = "high_nested_gates"
state = "working"
priority = 10
contains = ["match"]
all = [
  { any = [{ regex = ["w[io]n"] }, { contains = ["fallback"] }] },
]
not = [
  { contains = ["blocked"] },
]

[[rules]]
id = "line_regex"
state = "blocked"
priority = 20
line_regex = ["^exact line$"]
"#,
        ));

        let high = explain(Agent::Codex, "match win");
        assert_eq!(high.state, AgentState::Working);
        assert_eq!(
            high.matched_rule.as_ref().map(|rule| rule.id.as_str()),
            Some("high_nested_gates")
        );

        let not_gate = explain(Agent::Codex, "match win blocked");
        assert_eq!(not_gate.state, AgentState::Idle);
        assert_eq!(
            not_gate.matched_rule.as_ref().map(|rule| rule.id.as_str()),
            Some("low_contains")
        );

        let line = explain(Agent::Codex, "before\nexact line\nafter");
        assert_eq!(line.state, AgentState::Blocked);
        assert_eq!(
            line.matched_rule.as_ref().map(|rule| rule.id.as_str()),
            Some("line_regex")
        );
    });
}

// A synthetic terminal protocol: live controls may precede a named divider
// and an optional panel, but a newer prompt/output makes them historical.
#[test]
fn end_anchored_footer_gates_allow_only_auxiliary_tail() {
    with_manifest_dirs("footer-tail", || {
        write_local_codex(&rules_manifest(
            r#"
[[rules]]
id = "live_controls"
state = "blocked"
region = "whole_recent"
regex = ['(?i)(?:^|\n)controls:\s+(?:confirm-marker|select-marker\s+navigate-marker)\s+cancel-marker[ \t]*\n---[^\n]*(?:\npanel: \d+(?:\nrow: [^\n]+)+(?:\n… \+\d+ pending)?)?(?:\n[ \t]*)*\z']
"#,
        ));
        let footer = "controls: select-marker navigate-marker cancel-marker";
        for tail in [
            "--- name",
            "--- name\npanel: 5\nrow: active\nrow: pending\nrow: pending\nrow: pending\nrow: done\n",
            "--- name\npanel: 5\nrow: active\nrow: done\n… +3 pending",
        ] {
            let live = format!("old output\n{footer}\n{tail}");
            assert_eq!(explain(Agent::Codex, &live).state, AgentState::Blocked);
            for later in [
                "new output",
                "prompt:",
                "--- next\nprompt:",
                "prompt: continue…",
                "working: processing…",
                "…ordinary output",
                "finished…",
                "… +2 arbitrary words",
            ] {
                assert_eq!(
                    explain(Agent::Codex, &format!("{live}\n{later}")).state,
                    AgentState::Idle
                );
            }
        }
        for tail in [
            "--- name\n… +2 pending",
            "--- name\nrow: active",
            "--- name\npanel: 5",
            "--- name\npanel: 5\nrow: active\n  working: processing…",
            "--- name\npanel: 5\nrow: active\n  prompt: continue…",
        ] {
            assert_eq!(
                explain(Agent::Codex, &format!("{footer}\n{tail}")).state,
                AgentState::Idle
            );
        }
        for controls in [
            "controls: confirm-marker cancel-marker",
            "controls: select-marker\nnavigate-marker cancel-marker",
            "controls:\nselect-marker\nnavigate-marker\ncancel-marker",
        ] {
            assert_eq!(
                explain(Agent::Codex, &format!("{controls}\n--- name")).state,
                AgentState::Blocked
            );
        }
        for controls in [
            "controls: select-marker cancel-marker",
            "controls: navigate-marker cancel-marker",
            "controls: confirm-marker",
            "controls: select-marker unrelated navigate-marker cancel-marker",
            "controls: select-marker\nprompt: navigate-marker cancel-marker",
        ] {
            assert_eq!(
                explain(
                    Agent::Codex,
                    &format!("confirm-marker navigate-marker\n{controls}\n--- name")
                )
                .state,
                AgentState::Idle
            );
        }
    });
}

#[test]
fn paired_alternatives_require_complete_gates_at_bottom_buffer() {
    with_manifest_dirs("paired-alternatives", || {
        write_local_codex(&rules_manifest(
            r#"
[[rules]]
id = "paired"
state = "blocked"
region = "bottom_non_empty_lines(3)"
visible_blocker = true
any = [
  { all = [
    { contains = ["alpha heading"] },
    { regex = ['alpha\s+control\s*\z'] },
  ] },
  { all = [
    { contains = ["beta heading"] },
    { regex = ['beta\s+control\s*\z'] },
  ] },
]
"#,
        ));
        for text in [
            "alpha heading\nalpha control",
            "beta heading\nbeta\ncontrol",
        ] {
            let result = explain(Agent::Codex, text);
            assert_eq!(result.state, AgentState::Blocked);
            assert!(result.visible_blocker);
        }
        for text in [
            "alpha heading\nbeta control",
            "beta heading\nalpha control",
            "beta control",
            "beta heading",
            "beta heading\nbeta control\nnewer content",
            "beta heading\nfiller one\nfiller two\nbeta control",
        ] {
            let result = explain(Agent::Codex, text);
            assert!(result.matched_rule.is_none(), "{text}");
            assert!(!result.visible_blocker, "{text}");
        }
    });
}

#[test]
fn remote_manifest_loads_between_local_override_and_bundled() {
    with_manifest_dirs("remote-source", || {
        write_remote_codex(&remote_manifest("9999.01.01.1", "blocked", "remote-ready"));

        let explain = explain(Agent::Codex, "remote-ready");

        assert_eq!(explain.state, AgentState::Blocked);
        assert!(matches!(
            explain.source,
            Some(ManifestSource::Remote { .. })
        ));
        assert_eq!(explain.manifest_version.as_deref(), Some("9999.01.01.1"));
        assert_eq!(
            explain.cached_remote_version.as_deref(),
            Some("9999.01.01.1")
        );
    });
}

#[test]
fn fallback_explain_preserves_active_manifest_version() {
    with_manifest_dirs("fallback-version", || {
        write_remote_codex(&remote_manifest("9999.01.01.1", "blocked", "remote-ready"));

        let explain = explain(Agent::Codex, "ordinary prompt text");

        assert_eq!(explain.state, AgentState::Idle);
        assert_eq!(
            explain.fallback_reason.as_deref(),
            Some(DEFAULT_KNOWN_AGENT_IDLE_FALLBACK)
        );
        assert_eq!(explain.manifest_version.as_deref(), Some("9999.01.01.1"));
        assert!(matches!(
            explain.source,
            Some(ManifestSource::Remote { .. })
        ));
    });
}

#[test]
fn older_cached_remote_manifest_does_not_shadow_newer_bundled_manifest() {
    with_manifest_dirs("older-remote-bundled-fallback", || {
        write_remote_codex(&remote_manifest("2026.06.10.0", "blocked", "remote-ready"));

        let explain = explain(Agent::Codex, "remote-ready");

        assert!(matches!(explain.source, Some(ManifestSource::Bundled)));
        assert_eq!(
            explain.cached_remote_version.as_deref(),
            Some("2026.06.10.0")
        );
        assert!(explain
            .warning
            .as_deref()
            .is_some_and(|warning| warning.contains("older than bundled")));
    });
}

#[test]
fn local_override_shadows_cached_remote_manifest() {
    with_manifest_dirs("local-shadows-remote", || {
        write_remote_codex(&remote_manifest("9999.01.01.1", "blocked", "remote-ready"));
        write_local_codex(&local_manifest("idle", "local-ready"));

        let explain = explain(Agent::Codex, "local-ready");

        assert_eq!(explain.state, AgentState::Idle);
        assert!(matches!(explain.source, Some(ManifestSource::Override(_))));
        assert!(explain.local_override_shadowing_remote);
        assert_eq!(
            explain.cached_remote_version.as_deref(),
            Some("9999.01.01.1")
        );
    });
}

#[test]
fn invalid_local_override_falls_back_to_cached_remote_manifest() {
    with_manifest_dirs("invalid-local-remote-fallback", || {
        write_remote_codex(&remote_manifest("9999.01.01.1", "blocked", "remote-ready"));
        write_local_codex("id = ");

        let explain = explain(Agent::Codex, "remote-ready");

        assert_eq!(explain.state, AgentState::Blocked);
        assert!(matches!(
            explain.source,
            Some(ManifestSource::Remote { .. })
        ));
        assert!(explain.warning.is_some());
    });
}

#[test]
fn detection_uses_cached_manifest_until_explicit_reload() {
    with_manifest_dirs("cache-boundary", || {
        write_remote_codex(&remote_manifest("9999.01.01.1", "blocked", "cached-ready"));

        let cached = explain(Agent::Codex, "cached-ready");
        assert_eq!(cached.state, AgentState::Blocked);
        assert!(matches!(cached.source, Some(ManifestSource::Remote { .. })));
        assert_eq!(
            cached.matched_rule.as_ref().map(|rule| rule.id.as_str()),
            Some("test")
        );

        write_remote_codex_without_reload(&remote_manifest("9999.01.01.2", "working", "new-ready"));

        let unchanged = explain(Agent::Codex, "new-ready");
        assert_eq!(unchanged.state, AgentState::Idle);
        assert_eq!(
            unchanged.fallback_reason.as_deref(),
            Some(DEFAULT_KNOWN_AGENT_IDLE_FALLBACK)
        );
        assert_eq!(
            unchanged.cached_remote_version.as_deref(),
            Some("9999.01.01.1")
        );

        reload_manifests();

        let reloaded = explain(Agent::Codex, "new-ready");
        assert_eq!(reloaded.state, AgentState::Working);
        assert_eq!(
            reloaded.cached_remote_version.as_deref(),
            Some("9999.01.01.2")
        );
        assert_eq!(
            reloaded.matched_rule.as_ref().map(|rule| rule.id.as_str()),
            Some("test")
        );
    });
}

#[test]
fn compiled_rules_are_shared_until_manifest_reload() {
    with_manifest_dirs("shared-compiled-rules", || {
        write_remote_codex(&format!(
            "{}\nregex = ['^cached-[a-z]+$']\n",
            remote_manifest("9999.01.01.1", "blocked", "cached-ready")
        ));
        let first = load_manifest(Agent::Codex).unwrap();
        let second = load_manifest(Agent::Codex).unwrap();
        assert!(!first.compiled_rules.is_empty());
        assert_eq!(
            first.compiled_rules.as_ptr(),
            second.compiled_rules.as_ptr(),
            "cached loads must retain the same compiled rules and regex search caches"
        );

        write_remote_codex_without_reload(&format!(
            "{}\nregex = ['^new-[a-z]+$']\n",
            remote_manifest("9999.01.01.2", "working", "new-ready")
        ));
        let unchanged = load_manifest(Agent::Codex).unwrap();
        assert_eq!(
            first.compiled_rules.as_ptr(),
            unchanged.compiled_rules.as_ptr()
        );

        reload_manifests_for_agents(&[Agent::Codex]);
        let reloaded = load_manifest(Agent::Codex).unwrap();
        let shared_reload = load_manifest(Agent::Codex).unwrap();
        assert_ne!(
            first.compiled_rules.as_ptr(),
            reloaded.compiled_rules.as_ptr()
        );
        assert_eq!(
            reloaded.compiled_rules.as_ptr(),
            shared_reload.compiled_rules.as_ptr()
        );
        assert!(compiled_rule_matches(
            &first.compiled_rules[0],
            "cached-ready"
        ));
        assert!(!compiled_rule_matches(
            &first.compiled_rules[0],
            "new-ready"
        ));
        assert_eq!(
            explain(Agent::Codex, "new-ready").state,
            AgentState::Working
        );

        std::thread::scope(|scope| {
            for _ in 0..4 {
                let reloaded = &reloaded;
                scope.spawn(move || {
                    let loaded = load_manifest(Agent::Codex).unwrap();
                    assert_eq!(
                        loaded.compiled_rules.as_ptr(),
                        reloaded.compiled_rules.as_ptr()
                    );
                    for _ in 0..8 {
                        assert_eq!(detect(Agent::Codex, "new-ready").state, AgentState::Working);
                    }
                });
            }
        });
    });
}

#[test]
fn osc_regions_use_separate_inputs_and_share_rule_priority() {
    with_manifest_dirs("osc-regions", || {
        write_local_codex(&rules_manifest(
            r#"
[[rules]]
id = "screen"
state = "idle"
priority = 10
region = "whole_recent"
visible_idle = true
contains = ["screen-marker"]

[[rules]]
id = "title"
state = "working"
priority = 20
region = "osc_title"
visible_working = true
regex = ['^title-marker$']

[[rules]]
id = "progress"
state = "blocked"
priority = 30
region = "osc_progress"
visible_blocker = true
regex = ['^progress-marker$']
"#,
        ));
        for (screen, title, progress, state, rule) in [
            ("screen-marker", "", "", AgentState::Idle, "screen"),
            (
                "screen-marker",
                "title-marker",
                "",
                AgentState::Working,
                "title",
            ),
            (
                "screen-marker",
                "title-marker",
                "progress-marker",
                AgentState::Blocked,
                "progress",
            ),
            (
                "screen-marker title-marker progress-marker",
                "",
                "",
                AgentState::Idle,
                "screen",
            ),
        ] {
            let input = DetectionInput {
                screen,
                osc_title: title,
                osc_progress: progress,
            };
            let result = explain_with_input(Agent::Codex, input);
            assert_eq!(result.state, state);
            assert_eq!(
                result
                    .matched_rule
                    .as_ref()
                    .map(|matched| matched.id.as_str()),
                Some(rule)
            );
            let detection =
                crate::detect::detect_agent_with_osc(Some(Agent::Codex), screen, title, progress);
            assert_eq!(detection.state, state);
            assert_eq!(detection.visible_idle, state == AgentState::Idle);
            assert_eq!(detection.visible_working, state == AgentState::Working);
            assert_eq!(detection.visible_blocker, state == AgentState::Blocked);
        }
        let swapped = explain_with_input(
            Agent::Codex,
            DetectionInput {
                screen: "",
                osc_title: "progress-marker",
                osc_progress: "title-marker",
            },
        );
        assert!(swapped.matched_rule.is_none());
    });
}

#[test]
fn skip_rule_suppresses_state_update_without_visible_state_evidence() {
    with_manifest_dirs("skip-rule", || {
        write_local_codex(&rules_manifest(
            r#"
[[rules]]
id = "activity"
state = "working"
priority = 10
visible_working = true
contains = ["activity-marker"]

[[rules]]
id = "overlay"
state = "unknown"
priority = 20
skip_state_update = true
contains = ["overlay-marker"]
"#,
        ));
        let screen = "activity-marker overlay-marker";
        let result = explain(Agent::Codex, screen);
        assert_eq!(result.state, AgentState::Unknown);
        assert!(result.skip_state_update);
        assert_eq!(
            result.skipped_update_reason.as_deref(),
            Some("matched_rule:overlay")
        );
        assert!(!result.visible_idle);
        assert!(!result.visible_working);
        assert!(!result.visible_blocker);
        assert!(detect(Agent::Codex, screen).skip_state_update);
    });
}

#[test]
fn screen_regions_extract_structure_without_classifying_agent_state() {
    for (screen, spec, expected) in [
        ("old\n\nnew\n", "bottom_lines(2)", "\nnew\n"),
        (
            "before\n› input\nafter\n",
            "after_last_prompt_marker",
            "after\n",
        ),
        (
            "before\n› input\nafter\n",
            "before_current_prompt_marker",
            "before\n",
        ),
        (
            "before\n› input\nafter\n",
            "whole_recent_without_current_prompt_marker",
            "",
        ),
        (
            "no marker\n",
            "whole_recent_without_current_prompt_marker",
            "no marker\n",
        ),
        (
            "• old\n■ latest\n› input\n",
            "current_prompt_block_marker",
            "■ latest",
        ),
        (
            "• old\n■ latest\n› input\n",
            "after_current_prompt_block_marker",
            "■ latest\n› input\n",
        ),
        ("› old\n• new\n", "current_prompt_block_marker", ""),
        (
            "above\n\n───\nbody\n───\nfooter\n",
            "above_prompt_box",
            "above\n\n",
        ),
        (
            "above\n\n───\nbody\n───\nfooter\n",
            "last_non_empty_above_prompt_box",
            "above",
        ),
        (
            "above\n───\nbody\n───\nfooter\n",
            "prompt_box_body",
            "body\n",
        ),
        (
            "above\n───\nbody\n───\nfooter\n",
            "after_last_horizontal_rule",
            "footer\n",
        ),
    ] {
        assert_eq!(
            region(
                DetectionInput {
                    screen,
                    osc_title: "",
                    osc_progress: ""
                },
                spec
            ),
            expected,
            "region={spec}"
        );
    }
}

#[test]
fn all_bundled_manifests_parse_and_validate() {
    for agent in Agent::SCREEN_MANIFEST_AGENTS {
        assert!(
            bundled_manifest(agent).is_some(),
            "missing bundled manifest for {}",
            agent_label(agent)
        );
    }
}

// Compact control fragments from the named-lab TraeCode CLI 0.207.1 reads,
// rather than full-screen fixtures. Model/version/path/cost are incidental.
fn traex_context_composer(above: &str, prompt: &str, footer: &str) -> String {
    let prompt_line = if prompt.is_empty() {
        "❯".to_string()
    } else {
        format!("❯ {prompt}")
    };
    format!("{above}\n───────────────────────── lab ─\n{prompt_line}\n───────────────────────────────\n  {footer}\n")
}

fn traex_bordered_composer(above: &str, prompt: &str, footer: &str, width: usize) -> String {
    let prompt_line = if prompt.is_empty() {
        "❯".to_string()
    } else {
        format!("❯ {prompt}")
    };
    let border = "─".repeat(width);
    let footer = if footer.is_empty() {
        String::new()
    } else {
        format!("\n  {footer}")
    };
    format!("{above}\n{border}\n{prompt_line}\n{border}{footer}\n")
}

fn traex_halfblock_composer(above: &str) -> String {
    format!(
        "{above}\n\n❯ Use /skills to list available skills\n{}",
        "▀".repeat(219)
    )
}

fn traex_halfblock_composer_with_footer(above: &str, footer: &str) -> String {
    format!("{}\n  {footer}", traex_halfblock_composer(above))
}

#[test]
fn traex_halfblock_composer_replays_recorded_geometry() {
    let screen = traex_halfblock_composer("服务保持运行…");
    let result = explain(Agent::Traex, &screen);

    assert_eq!(screen.lines().next_back().unwrap().chars().count(), 219);
    assert_eq!(result.state, AgentState::Idle, "{screen}");
    assert_eq!(
        result.matched_rule.as_ref().map(|rule| rule.id.as_str()),
        Some("observed_screen_idle")
    );
    assert!(result.visible_idle);
}

#[test]
fn traex_halfblock_composer_preserves_active_and_blocked_precedence() {
    let working = traex_halfblock_composer(
        "◆ Working… (5s • esc to interrupt) · 1 shell running… · /ps to manage",
    );
    let without_osc = explain(Agent::Traex, &working);
    assert_eq!(without_osc.state, AgentState::Working, "{working}");
    assert_eq!(
        without_osc
            .matched_rule
            .as_ref()
            .map(|rule| rule.id.as_str()),
        Some("current_interrupt_working")
    );
    let with_osc = super::super::detect_agent_with_osc(
        Some(Agent::Traex),
        &traex_halfblock_composer(""),
        "⠋ lab",
        "",
    );
    assert_eq!(with_osc.state, AgentState::Working);

    for panel in [
        "─────────────────────\n  Would you like to run the following command?\n  $ printf HERDR_PERMISSION_PROBE\n❯ 1. Yes, proceed (y)\n  5. No, and tell TraeCode CLI what to do differently (esc)\n  enter confirm  |  esc cancel",
        "─────────────────────\n  Question 1/1 (1 unanswered)\n  Should the probe color be red or blue?\n  ❯ 1. Red (Recommended)\n    2. Blue\n  tab add notes  |  enter submit answer  |  esc interrupt",
    ] {
        for blocked in [
            traex_halfblock_composer(panel),
            traex_halfblock_composer_with_footer(
                panel,
                "changed model · wrapped path\n  permission footer changed · ← for agents",
            ),
        ] {
            let result = explain(Agent::Traex, &blocked);
            assert_eq!(result.state, AgentState::Blocked, "{blocked}");
            assert!(result.visible_blocker, "{blocked}");
        }
    }

    let unknown_activity = traex_halfblock_composer("◆ Future activity… (5s • esc to interrupt)");
    let result = explain(Agent::Traex, &unknown_activity);
    assert_eq!(result.state, AgentState::Working, "{unknown_activity}");
    assert!(result.visible_working);

    for status in [
        "◆ Future activity… (5s • esc to interrupt)",
        "✦ 状态文字换行\n  继续执行 (6s • esc to interrupt) · 1 shell running…",
    ] {
        let active_hybrid = traex_halfblock_composer_with_footer(
            status,
            "changed model · wrapped path\n  permission footer changed · ← for agents",
        );
        let result = explain(Agent::Traex, &active_hybrid);
        assert_eq!(result.state, AgentState::Working, "{active_hybrid}");
        assert!(result.visible_working, "{active_hybrid}");
        assert_eq!(
            result.matched_rule.as_ref().map(|rule| rule.id.as_str()),
            Some("current_interrupt_working"),
            "{active_hybrid}"
        );
    }

    let typed_prompt = format!("❯ Keep working\n{}", "▀".repeat(219));
    let result = explain(Agent::Traex, &typed_prompt);
    assert_eq!(result.state, AgentState::Idle, "{typed_prompt}");
    assert!(result.visible_idle);
}

#[test]
fn traex_loaded_context_composer_accepts_captured_truncated_footer() {
    let screen = traex_context_composer(
        "◆ 你好，宇航！今天想一起处理什么？",
        "hello",
        "GPT-5.6-Sol high · Context 95% … ▧ Workspace Edit",
    );
    let result = explain(Agent::Traex, &screen);

    assert_eq!(result.state, AgentState::Idle, "{screen}");
    assert!(result.visible_idle);
    assert_eq!(
        result.matched_rule.as_ref().map(|rule| rule.id.as_str()),
        Some("observed_screen_idle")
    );
}

#[test]
fn traex_loaded_context_composer_is_not_required_for_live_idle() {
    for (prompt, footer) in [
        (
            "Find and fix a bug in @filename",
            "GPT-5.6-Sol high · Context 100% left · ⎇ herdr · /work…",
        ),
        ("", "another model low · Context 93% left · $0.000"),
        (
            "a long input\nwrapped onto the next line",
            "GPT-5.6-Sol high · Context 92% left · ⎇ h…",
        ),
        ("typed but not submitted", "new unknown footer"),
        ("", ""),
    ] {
        let screen = traex_context_composer("◆ Completed", prompt, footer);
        let result = super::super::detect_agent(Some(Agent::Traex), &screen);
        assert_eq!(result.state, AgentState::Idle, "{screen}");
        assert!(result.visible_idle);
        assert_eq!(
            super::super::detect_agent(None, &screen).state,
            AgentState::Unknown
        );
    }

    let footer = "GPT-5.6-Sol high · Context 100% left · ⎇ herdr";
    let ready = traex_context_composer("", "Find a bug", footer);
    for screen in [
        footer.to_string(),
        format!("❯ Find a bug\n  {footer}"),
        format!("────────────────\n  {footer}"),
        ready.replace("❯ Find a bug\n", ""),
        format!("{ready}user@host:~$ "),
    ] {
        let result = super::super::detect_agent(Some(Agent::Traex), &screen);
        assert_eq!(result.state, AgentState::Idle, "{screen}");
        assert!(result.visible_idle);
    }

    // Historical activity/approval text must not override the live composer.
    let stale = traex_context_composer(
        "◈ Working… (2s • esc to interrupt)\nWould you like to run the following command?\nYes, proceed\nenter confirm | esc cancel\n◆ Completed",
        "Find a bug",
        footer,
    );
    assert_eq!(
        super::super::detect_agent(Some(Agent::Traex), &stale).state,
        AgentState::Idle
    );
}

#[test]
fn traex_current_interrupt_control_is_label_independent() {
    for status in [
        "◈ Working… (4s • esc to interrupt) · 1 shell running… · /ps to manage",
        "◇ Future phase 47 (6s • esc to interrupt)",
        "❖ 等待外部服务 (2s • esc to interrupt)",
        "✦ Esperando herramienta (3s • esc to interrupt)",
        "◆ Überprüfung läuft (5s • esc to interrupt)",
        "✧ 新しい処理状態 (9s • esc to interrupt)",
        "◆\tPhase-with-punctuation: I/O? (10s • esc to interrupt) · new control",
        "◆   Unknown activity (10s • esc to interrupt) · 1 shell running… · /ps to manage",
        "◆ Label wraps before the\n  control line (10s • esc to interrupt) · extra control\n  wrapped continuation",
        "◆ 状态文字也可能换行\n  并继续 (5s • esc   to\ninterrupt) · 1 shell running… · /ps to\n  manage",
    ] {
        let screen = traex_context_composer(
            status,
            "Find a bug",
            "GPT-5.6-Sol high · Context 93% left · /work…",
        );
        // No OSC available: exercise the actual rendered fallback.
        let result = explain(Agent::Traex, &screen);
        assert_eq!(result.state, AgentState::Working, "{screen}");
        assert!(result.visible_working);
        assert!(!result.visible_idle);
        assert_eq!(
            result.matched_rule.as_ref().map(|rule| rule.id.as_str()),
            Some("current_interrupt_working"),
            "{screen}"
        );
        assert_eq!(
            super::super::detect_agent(None, &screen).state,
            AgentState::Unknown,
            "an unidentified process must not inherit TraeX activity: {screen}"
        );
    }

    let captured_truncated = traex_context_composer(
        "◆ Working… (5s • esc to interrupt)",
        "hello",
        "GPT-5.6-Sol high · Context 95% … ▧ Workspace Edit",
    );
    let result = super::super::detect_agent(Some(Agent::Traex), &captured_truncated);
    assert_eq!(result.state, AgentState::Working, "{captured_truncated}");
    assert!(result.visible_working);
    assert!(!result.visible_idle);

    let ready = traex_context_composer("", "Find a bug", "model · Context 93% left");
    assert_eq!(
        super::super::detect_agent_with_osc(Some(Agent::Traex), &ready, "⠋ lab", "").state,
        AgentState::Working
    );
    // Static titles are not sufficient. The current interrupt control, rather
    // than any catalogue of status labels, is the visible activity authority.
    assert_eq!(
        osc_explain(Agent::Traex, "", "herdr", "").state,
        AgentState::Unknown
    );
}

#[test]
fn traex_captured_current_activity_control_is_structural() {
    // Exact current tail captured from TraeCode CLI 0.207.1 in the final named
    // lab. The diamond frame was not among the previously observed frames.
    let active = "▍ anything else.\n\n\n⋄ Working… (3s • esc to interrupt)\n──────────────────────────────── Start conversation ─\n❯ Improve documentation in @filename\n─────────────────────────────────────────────────────\n  GPT-5.6-Sol high… ▧ Workspace Edit · ← for agents\n";
    let result = explain(Agent::Traex, active);
    assert_eq!(result.state, AgentState::Working, "{active}");
    assert!(result.visible_working, "{active}");
    assert_eq!(
        result.matched_rule.as_ref().map(|rule| rule.id.as_str()),
        Some("current_interrupt_working")
    );

    // The same captured control is historical once ordinary response text is
    // below it; only the block immediately adjacent to the composer is live.
    let historical = active.replace(
        "⋄ Working… (3s • esc to interrupt)\n",
        "⋄ Working… (3s • esc to interrupt)\nordinary completed response\n",
    );
    let result = explain(Agent::Traex, &historical);
    assert_eq!(result.state, AgentState::Idle, "{historical}");
    assert!(result.visible_idle, "{historical}");
    assert_eq!(
        result.matched_rule.as_ref().map(|rule| rule.id.as_str()),
        Some("observed_screen_idle")
    );

    let settled = active.replace(
        "⋄ Working… (3s • esc to interrupt)",
        "◆ Ran sleep 15; printf 'TRAE_POST_REVIEW_DONE\\n'\n  └ TRAE_POST_REVIEW_DONE",
    );
    let result = explain(Agent::Traex, &settled);
    assert_eq!(result.state, AgentState::Idle, "{settled}");
    assert!(result.visible_idle, "{settled}");
}

#[test]
fn traex_observed_idle_is_footer_and_layout_independent() {
    for (width, prompt, footer) in [
        (20, "", ""),
        (38, "typed but not submitted", "new model · unknown footer"),
        (
            120,
            "first line\nwrapped second line",
            "permission text changed again",
        ),
    ] {
        let screen = traex_bordered_composer("◆ Completed", prompt, footer, width);
        let result = explain(Agent::Traex, &screen);
        assert_eq!(result.state, AgentState::Idle, "{screen}");
        assert!(result.visible_idle, "{screen}");
        assert_eq!(
            result.matched_rule.as_ref().map(|rule| rule.id.as_str()),
            Some("observed_screen_idle")
        );
    }

    let typed_halfblock = format!(
        "◆ Completed\n\n❯ typed but not submitted\n{}",
        "▀".repeat(37)
    );
    let result = explain(Agent::Traex, &typed_halfblock);
    assert_eq!(result.state, AgentState::Idle, "{typed_halfblock}");
    assert!(result.visible_idle);

    for unreadable in ["", "   \n\t"] {
        let result = explain(Agent::Traex, unreadable);
        assert_eq!(result.state, AgentState::Unknown, "{unreadable:?}");
        assert!(!result.visible_idle);
    }
}

#[test]
fn traex_live_screen_without_current_activity_is_idle() {
    let captured_tail = format!(
        "{} Define herdr agent instructions ▄\n❯ Explain this codebase\n{}\n  GPT-5.6-Luna medium · Context 63% left · ⎇ herdr · /data00/home/chengyuhang/.treehouse/herdr-8a0084/1/herdr · No committed line changes                              ☢ Full Access (shift+tab to cycle) · ← for agents\n",
        "▄".repeat(219),
        "▀".repeat(219),
    );

    for screen in [
        captured_tail,
        "◆ Completed\n❯ next\n▀▀▀▀▀▀▀▀▀▀▀\n  a completely different footer".to_string(),
        "◆ Completed\n❯ next\n▀▀▀▀▀▀▀▀▀▀▀".to_string(),
        "◆ Completed\n❯ next\n▀▀▀▀▀▀▀▀▀▀▀\n  model · a wrapped footer\n  path · permission changed"
            .to_string(),
        "◆ Completed\ncurrent composer chrome changed".to_string(),
        "historic ◈ Working… (20s • esc to interrupt)\n◆ Completed\ncurrent transcript".to_string(),
    ] {
        let result = explain(Agent::Traex, &screen);
        assert_eq!(result.state, AgentState::Idle, "{screen}");
        assert!(result.visible_idle, "{screen}");
        assert_eq!(
            result.matched_rule.as_ref().map(|rule| rule.id.as_str()),
            Some("observed_screen_idle"),
            "{screen}"
        );
    }

    let unidentified = super::super::detect_agent(None, "◆ Completed\ncurrent transcript");
    assert_eq!(unidentified.state, AgentState::Unknown);
    assert!(!unidentified.visible_idle);
}

#[test]
fn traex_historic_activity_and_waits_do_not_override_current_composer() {
    for historic in [
        "◆ Waiting for command (20s • esc to interrupt) · 1 shell running… · /ps to manage\nWould you like to run the following command?\nYes, proceed\nenter confirm | esc cancel\n◆ Completed",
        "◆ ◆ Waiting for command (20s • esc to interrupt) · 1 shell running… · /ps to manage\n  Would you like to run the following command? Yes, proceed enter confirm | esc cancel",
        "✦ Esperando herramienta (20s • esc to interrupt) · future controls\n◆ Completed",
    ] {
        let screen = traex_bordered_composer(historic, "next request", "anything", 52);
        let result = explain(Agent::Traex, &screen);
        assert_eq!(result.state, AgentState::Idle, "{screen}");
        assert!(result.visible_idle);
    }

    let stale_hybrid = traex_halfblock_composer_with_footer(
        "◆ Working… (2s • esc to interrupt)\nordinary completed response",
        "changed model · path · permission",
    );
    let result = explain(Agent::Traex, &stale_hybrid);
    assert_eq!(result.state, AgentState::Idle, "{stale_hybrid}");
    assert!(result.visible_idle, "{stale_hybrid}");
    assert_eq!(
        result.matched_rule.as_ref().map(|rule| rule.id.as_str()),
        Some("observed_screen_idle")
    );
}

#[test]
fn traex_loaded_approval_and_question_panels_block_without_osc() {
    for panel in [
        "─────────────────────\n  Would you like to run the following command?\n  $ printf HERDR_PERMISSION_PROBE\n❯ 1. Yes, proceed (y)\n  5. No, and tell TraeCode CLI what to do differently (esc)\n  enter confirm  |  esc cancel\n",
        "─────────────────────\n  Question 1/1 (1 unanswered)\n  Should the probe color be red or blue?\n  ❯ 1. Red (Recommended)\n    2. Blue\n  tab add notes  |  enter submit answer  |  esc interrupt\n",
        "─────────────────────\n  Would you like to run the following\n  command?\n❯ 1. Yes, proceed (y)\n  enter confirm | esc cancel\n",
        "─────────────────────\n  Question 1/1 (1 unanswered)\n  ❯ 1. Blue (Recommended)\n    2. Red\n  tab add notes | enter submit answer\n  esc interrupt\n",
    ] {
        let result = super::super::detect_agent(Some(Agent::Traex), panel);
        assert_eq!(result.state, AgentState::Blocked);
        assert!(result.visible_blocker);
        let screen = format!("{panel}{}", traex_context_composer("◆ Completed", "", "model · Context 93% left"));
        assert_eq!(super::super::detect_agent(Some(Agent::Traex), &screen).state, AgentState::Idle);
    }
}

#[test]
fn traex_manifest_matches_only_captured_terminal_states() {
    let idle = osc_explain(
        Agent::Traex,
        "TRAE CLI Next (v0.200.19)\n────────────────────────\n❯ Use /skills to list available skills\n────────────────────────\n  GPT-5.6-Sol m… ▰ Full Access (shift+tab to cycle)",
        "tmp",
        "",
    );
    assert_eq!(idle.state, AgentState::Idle);
    assert_eq!(
        idle.matched_rule.as_ref().map(|rule| rule.id.as_str()),
        Some("observed_screen_idle")
    );
    assert!(idle.visible_idle);

    let workspace_edit_idle = explain(
        Agent::Traex,
        "TRAE CLI Next (v0.200.19)\n────────────────────────\n❯ Improve documentation in @filename\n──────────────────────────────────────────────────────\n  GPT-5.6-Sol… ◐ Workspace Edit (shift+tab to cycle)",
    );
    assert_eq!(workspace_edit_idle.state, AgentState::Idle);
    assert_eq!(
        workspace_edit_idle
            .matched_rule
            .as_ref()
            .map(|rule| rule.id.as_str()),
        Some("observed_screen_idle")
    );
    assert!(workspace_edit_idle.visible_idle);

    for footer in [
        "GPT-5.6-Sol m… ▰ Full Access",
        "GPT-5.6-Sol… ◐ Workspace Edit",
    ] {
        let no_hint = explain(
            Agent::Traex,
            &format!(
                "TRAE CLI Next (v0.200.19)\n────────────────────────\n❯ Use /skills to list available skills\n────────────────────────\n  {footer}"
            ),
        );
        assert_eq!(no_hint.state, AgentState::Idle);
        assert_eq!(
            no_hint.matched_rule.as_ref().map(|rule| rule.id.as_str()),
            Some("observed_screen_idle")
        );
        assert!(no_hint.visible_idle);
    }

    let osc_working = osc_explain(
        Agent::Traex,
        "❯ Use /skills to list available skills\n  GPT-5.6-Sol m… ▰ Full Access (shift+tab to cycle)",
        "⠋ tmp",
        "",
    );
    assert_eq!(osc_working.state, AgentState::Working);
    assert_eq!(
        osc_working
            .matched_rule
            .as_ref()
            .map(|rule| rule.id.as_str()),
        Some("osc_spinner_working")
    );
    assert!(osc_working.visible_working);

    for status_line in [
        "◈ Working… (2s • esc to interrupt)",
        "◇ Working… (6s • esc to interrupt) · 1 shell running…",
    ] {
        let visible_working = explain(
            Agent::Traex,
            &traex_context_composer(
                status_line,
                "",
                "GPT-5.6-Sol m… ▰ Full Access (shift+tab to cycle)",
            ),
        );
        assert_eq!(visible_working.state, AgentState::Working);
        assert_eq!(
            visible_working
                .matched_rule
                .as_ref()
                .map(|rule| rule.id.as_str()),
            Some("current_interrupt_working")
        );
    }

    for trust_prompt in [
        "Do you trust the contents of this directory?\n❯ 1. Yes, continue\n  2. No, quit\nPress enter to continue",
        "Folder access\n/task/fixture\nDo you trust the contents of this directory? Working with untrusted contents comes with higher risk of prompt injection.\n❯ 1. Yes, continue\n  2. No, quit\nenter continue  |  esc quit",
    ] {
        let trust = explain(Agent::Traex, trust_prompt);
        assert_eq!(trust.state, AgentState::Blocked, "{trust_prompt}");
        assert_eq!(
            trust.matched_rule.as_ref().map(|rule| rule.id.as_str()),
            Some("directory_trust_prompt")
        );
        assert!(trust.visible_blocker);
    }

    let alias_migration = explain(
        Agent::Traex,
        "TRAE CLI Next is installed.\nDo you want to point Coco command aliases to TRAE\nCLI Next?\n❯ Switch aliases\n  Keep Coco",
    );
    assert_eq!(alias_migration.state, AgentState::Blocked);
    assert_eq!(
        alias_migration
            .matched_rule
            .as_ref()
            .map(|rule| rule.id.as_str()),
        Some("alias_migration_prompt")
    );

    let observed = explain(Agent::Traex, "an observed Traex surface");
    assert_eq!(observed.state, AgentState::Idle);
    assert_eq!(
        observed.matched_rule.as_ref().map(|rule| rule.id.as_str()),
        Some("observed_screen_idle")
    );
    assert_eq!(observed.fallback_reason, None);
    assert!(observed.visible_idle);
    assert!(!observed.visible_working);
    assert!(!observed.visible_blocker);
}

#[test]
fn manifest_validation_rejects_unknown_fields_empty_rules_invalid_regions_and_regexes() {
    assert!(parse_manifest(
        r#"
id = "codex"

[[rules]]
id = "typo"
state = "working"
contain = ["Working"]
"#
    )
    .is_err());
    assert!(parse_manifest(
        r#"
id = "codex"

[[rules]]
id = "empty"
state = "working"
"#
    )
    .is_err());
    assert!(parse_manifest(
        r#"
id = "codex"

[[rules]]
id = "bad_region"
state = "working"
region = "after_last_promt_marker"
contains = ["Working"]
"#
    )
    .is_err());
    assert!(parse_manifest(
        r#"
id = "codex"

[[rules]]
id = "bad_regex"
state = "working"
regex = ["["]
"#
    )
    .is_err());
    assert!(parse_manifest(
        r#"
id = "codex"

[[rules]]
id = "bad_nested_regex"
state = "working"
any = [{ line_regex = ["["] }]
"#
    )
    .is_err());
}

#[test]
fn manifest_validation_keeps_skip_rules_neutral() {
    assert!(parse_manifest(
        r#"
id = "codex"

[[rules]]
id = "bad_skip_state"
state = "idle"
skip_state_update = true
contains = ["menu"]
"#
    )
    .is_err());
    assert!(parse_manifest(
        r#"
id = "codex"

[[rules]]
id = "bad_skip_visible"
state = "unknown"
skip_state_update = true
visible_blocker = true
contains = ["menu"]
"#
    )
    .is_err());
}

#[test]
fn manifest_validation_rejects_excessive_rule_count() {
    let mut manifest = String::from(
        r#"
id = "codex"
"#,
    );
    for index in 0..129 {
        manifest.push_str(&format!(
            r#"
[[rules]]
id = "rule_{index}"
state = "idle"
contains = ["ready"]
"#
        ));
    }
    assert!(parse_manifest(&manifest).is_err());
}

#[test]
fn manifest_validation_rejects_excessive_gate_depth() {
    let manifest = r#"
id = "codex"

[[rules]]
id = "deep"
state = "idle"
contains = ["ready"]
all = [
  { contains = ["1"], all = [
    { contains = ["2"], all = [
      { contains = ["3"], all = [
        { contains = ["4"], all = [
          { contains = ["5"], all = [
            { contains = ["6"], all = [
              { contains = ["7"], all = [
                { contains = ["8"], all = [
                  { contains = ["9"] },
                ] },
              ] },
            ] },
          ] },
        ] },
      ] },
    ] },
  ] },
]
"#;
    assert!(parse_manifest(manifest).is_err());
}

#[test]
fn manifest_validation_rejects_excessive_matchers() {
    let matchers = (0..33)
        .map(|index| format!(r#""m{index}""#))
        .collect::<Vec<_>>()
        .join(", ");
    let manifest = format!(
        r#"
id = "codex"

[[rules]]
id = "many"
state = "idle"
contains = [{matchers}]
"#
    );
    assert!(parse_manifest(&manifest).is_err());
}

#[test]
fn bottom_non_empty_lines_uses_bottom_occurrence_for_repeated_text() {
    let content = "marker\nold\n\nmiddle\nmarker\nnew\n";
    assert_eq!(
        region(
            DetectionInput {
                screen: content,
                osc_title: "",
                osc_progress: ""
            },
            "bottom_non_empty_lines(2)"
        ),
        "marker\nnew\n"
    );
}

#[test]
fn top_non_empty_lines_uses_top_occurrence_for_repeated_text() {
    let content = "\nmarker\nold\n\nmiddle\nmarker\nnew\n";
    assert_eq!(
        region(
            DetectionInput {
                screen: content,
                osc_title: "",
                osc_progress: ""
            },
            "top_non_empty_lines(2)"
        ),
        "\nmarker\nold\n"
    );
}

#[test]
fn top_non_empty_lines_requires_a_canonical_positive_bounded_count() {
    let name = "top_non_empty_lines";
    assert!(validate_region_name(&format!("{name}(1)")).is_ok());
    assert!(validate_region_name(&format!("{name}({})", u16::MAX)).is_ok());
    for count in ["0", "01", "+1", "65536", "999999999999999999999999"] {
        assert!(
            validate_region_name(&format!("{name}({count})")).is_err(),
            "{name} accepted invalid count {count}"
        );
    }
}

#[test]
fn top_non_empty_lines_requires_engine_three_when_declared() {
    let manifest = r#"
id = "codex"
version = "1"
min_engine_version = 2

[[rules]]
id = "background"
state = "working"
region = " top_non_empty_lines(1) "
contains = ["active"]
"#;
    assert!(parse_manifest(manifest).is_err());
}

#[test]
fn antigravity_manifest_detects_standalone_esc_cancel_queued_footer_and_multiline_steps() {
    with_manifest_dirs("agy-working-rules", || {
        // Standalone "esc to cancel" line directly under the divider.
        let standalone_footer = explain(
            Agent::Antigravity,
            concat!(
                "────────────────────────────────────────────────────────────\n",
                ">\n",
                "────────────────────────────────────────────────────────────\n",
                "esc to cancel   auto · Gemini Neon · high\n",
            ),
        );
        assert_eq!(standalone_footer.state, AgentState::Working);
        assert_eq!(
            standalone_footer
                .matched_rule
                .as_ref()
                .map(|r| r.id.as_str()),
            Some("esc_cancel_footer_working")
        );
        assert!(standalone_footer.visible_working);

        // "esc to cancel" line followed by a queued-messages footer row.
        let queued_below_esc = explain(
            Agent::Antigravity,
            concat!(
                "────────────────────────────────────────────────────────────\n",
                "esc to cancel   auto · Gemini Neon · high\n",
                "press ↑ to edit queued messages\n",
            ),
        );
        assert_eq!(queued_below_esc.state, AgentState::Working);
        assert_eq!(
            queued_below_esc
                .matched_rule
                .as_ref()
                .map(|r| r.id.as_str()),
            Some("esc_cancel_footer_working")
        );

        // Footer showing only "press ↑ to edit queued messages" while busy.
        let queued_only_footer = explain(
            Agent::Antigravity,
            concat!(
                "────────────────────────────────────────────────────────────\n",
                "> follow-up\n",
                "────────────────────────────────────────────────────────────\n",
                "press ↑ to edit queued messages   auto · Gemini Neon · high\n",
            ),
        );
        assert_eq!(queued_only_footer.state, AgentState::Working);
        assert_eq!(
            queued_only_footer
                .matched_rule
                .as_ref()
                .map(|r| r.id.as_str()),
            Some("queued_messages_footer_working")
        );

        // Multi-line "3/7 steps" spinner without an esc-cancel footer.
        let multiline_steps_spinner = explain(
            Agent::Antigravity,
            concat!(
                "⠋ 3/7 steps\n",
                "  ✓ Fetch upstream commits\n",
                "  ⠋ Resolve merge conflicts\n",
                "  ○ Run test suite\n",
                "────────────────────────────────────────────────────────────\n",
                ">\n",
                "────────────────────────────────────────────────────────────\n",
            ),
        );
        assert_eq!(multiline_steps_spinner.state, AgentState::Working);
        assert_eq!(
            multiline_steps_spinner
                .matched_rule
                .as_ref()
                .map(|r| r.id.as_str()),
            Some("spinner_working")
        );

        // Same-line border + "esc to cancel" stays working.
        let same_line_esc = explain(
            Agent::Antigravity,
            "───────────────────────────────── esc to cancel   auto\n",
        );
        assert_eq!(same_line_esc.state, AgentState::Working);
        assert_eq!(
            same_line_esc.matched_rule.as_ref().map(|r| r.id.as_str()),
            Some("esc_cancel_border_working")
        );

        // Composer draft text quoting dialog/menu hints must not hijack footer or blocker rules.
        let draft_quotes_permission_while_working = explain(
            Agent::Antigravity,
            concat!(
                "────────────────────────────────────────────────────────────\n",
                "> explain why it showed\n",
                "↑/↓ Navigate · tab Amend · ctrl+g edit/expand command\n",
                "────────────────────────────────────────────────────────────\n",
                "esc to cancel   auto · Gemini Neon · high\n",
            ),
        );
        assert_eq!(
            draft_quotes_permission_while_working.state,
            AgentState::Working
        );
        assert_eq!(
            draft_quotes_permission_while_working
                .matched_rule
                .as_ref()
                .map(|r| r.id.as_str()),
            Some("esc_cancel_footer_working")
        );

        let draft_quotes_permission_while_idle = explain(
            Agent::Antigravity,
            concat!(
                "────────────────────────────────────────────────────────────\n",
                "> explain why it showed\n",
                "↑/↓ Navigate · tab Amend · enter Select · tab Complete\n",
                "────────────────────────────────────────────────────────────\n",
                "? for shortcuts   auto · Gemini Neon · high\n",
            ),
        );
        assert_eq!(draft_quotes_permission_while_idle.state, AgentState::Idle);
        assert_eq!(
            draft_quotes_permission_while_idle
                .matched_rule
                .as_ref()
                .map(|r| r.id.as_str()),
            Some("idle_footer")
        );

        // Multiline draft containing "? for shortcuts" inside the prompt box must not
        // suppress an active "esc to cancel" or queued-messages footer below the divider.
        let draft_mentions_shortcuts_esc = explain(
            Agent::Antigravity,
            concat!(
                "────────────────────────────────────────────────────────────\n",
                "> check why the idle line says\n",
                "? for shortcuts\n",
                "────────────────────────────────────────────────────────────\n",
                "esc to cancel   auto · Gemini Neon · high\n",
            ),
        );
        assert_eq!(draft_mentions_shortcuts_esc.state, AgentState::Working);
        assert_eq!(
            draft_mentions_shortcuts_esc
                .matched_rule
                .as_ref()
                .map(|r| r.id.as_str()),
            Some("esc_cancel_footer_working")
        );

        let draft_mentions_shortcuts_queued = explain(
            Agent::Antigravity,
            concat!(
                "────────────────────────────────────────────────────────────\n",
                "> check why the idle line says\n",
                "? for shortcuts\n",
                "────────────────────────────────────────────────────────────\n",
                "press ↑ to edit queued messages   auto · Gemini Neon · high\n",
            ),
        );
        assert_eq!(draft_mentions_shortcuts_queued.state, AgentState::Working);
        assert_eq!(
            draft_mentions_shortcuts_queued
                .matched_rule
                .as_ref()
                .map(|r| r.id.as_str()),
            Some("queued_messages_footer_working")
        );

        // Dialogs outrank working footer rules and remain blocked, even with a queued row below.
        let permission_dialog = explain(
            Agent::Antigravity,
            concat!(
                "↑/↓ Navigate · tab Amend · ctrl+g edit/expand command\n",
                "esc to cancel\n",
                "press ↑ to edit queued messages\n",
            ),
        );
        assert_eq!(permission_dialog.state, AgentState::Blocked);
        assert_eq!(
            permission_dialog
                .matched_rule
                .as_ref()
                .map(|r| r.id.as_str()),
            Some("permission_prompt")
        );

        let question_dialog = explain(
            Agent::Antigravity,
            concat!(
                "↑/↓ Navigate · enter Select · esc Skip\n",
                "esc to cancel\n",
                "press ↑ to edit queued messages\n",
            ),
        );
        assert_eq!(question_dialog.state, AgentState::Blocked);
        assert_eq!(
            question_dialog.matched_rule.as_ref().map(|r| r.id.as_str()),
            Some("question_prompt")
        );

        // Slash menu with "esc to cancel" stays idle even when historical spinner text
        // remains within the last 12 non-empty lines.
        let slash_menu = explain(
            Agent::Antigravity,
            concat!(
                "Previous output quoted:\n",
                "⠋ 3/7 steps\n",
                "/compact   Compact conversation\n",
                "↑/↓ Navigate · enter Select · tab Complete\n",
                "esc to cancel\n",
            ),
        );
        assert_eq!(slash_menu.state, AgentState::Idle);
        assert_eq!(
            slash_menu.matched_rule.as_ref().map(|r| r.id.as_str()),
            Some("slash_menu_idle")
        );
        assert!(slash_menu.visible_idle);

        // Idle prompt with "? for shortcuts" overrides both draft "esc to cancel" text and
        // historical braille spinner text within the last 12 lines.
        let idle_prompt = explain(
            Agent::Antigravity,
            concat!(
                "Previous output quoted:\n",
                "⠋ 3/7 steps\n",
                "────────────────────────────────────────────────────────────\n",
                "> note\n",
                "esc to cancel\n",
                "────────────────────────────────────────────────────────────\n",
                "? for shortcuts · 1 task   auto · Gemini Neon · high\n",
            ),
        );
        assert_eq!(idle_prompt.state, AgentState::Idle);
        assert_eq!(
            idle_prompt.matched_rule.as_ref().map(|r| r.id.as_str()),
            Some("idle_footer")
        );
        assert!(idle_prompt.visible_idle);
    });
}
