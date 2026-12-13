//! `drust-prompt` 的单元测试。
//!
//! 覆盖：段落渲染与优先级、AGENTS.md 的发现与截断、Unix 毫秒到本地时间的换算、
//! 稳定上下文与易变运行时上下文的组装。

use std::fs;
use std::path::Path;

use tempfile::TempDir;

use super::*;

/// 建临时目录；`tempfile` 是 workspace 已有的 dev-dependency。
fn tempdir() -> TempDir {
    tempfile::tempdir().expect("create temp dir")
}

/// 写文件，父目录不存在时自动创建。
fn write_file(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(path, body).expect("write file");
}

// ---- 段落渲染、优先级与标题映射 ----
#[test]
fn empty_builder_renders_empty_string() {
    assert_eq!(PromptBuilder::new().render(), "");
}

#[test]
fn blank_sections_are_skipped() {
    let rendered = PromptBuilder::new()
        .section("persona", PRIORITY_PERSONA, "   \n\t")
        .render();
    assert_eq!(rendered, "");
}

#[test]
fn sections_render_in_priority_order() {
    let rendered = PromptBuilder::new()
        .section("late", 30, "third-body")
        .section("first", 10, "first-body")
        .section("middle", 20, "second-body")
        .render();

    let first = rendered.find("first-body").expect("first body");
    let second = rendered.find("second-body").expect("second body");
    let third = rendered.find("third-body").expect("third body");
    assert!(
        first < second && second < third,
        "unexpected order: {rendered}"
    );
    assert!(rendered.contains("## late"));
    assert!(
        rendered.contains("\n\n## "),
        "sections must be separated by a blank line: {rendered}"
    );
}

#[test]
fn equal_priority_keeps_insertion_order() {
    let rendered = PromptBuilder::new()
        .section("alpha", 5, "alpha-body")
        .section("beta", 5, "beta-body")
        .render();
    let alpha = rendered.find("alpha-body").expect("alpha");
    let beta = rendered.find("beta-body").expect("beta");
    assert!(alpha < beta, "unexpected order: {rendered}");
}

#[test]
fn known_ids_get_chinese_titles_and_unknown_ids_pass_through() {
    let rendered = PromptBuilder::new()
        .section("persona", 1, "persona-body")
        .section("instructions", 2, "instructions-body")
        .section("项目指令（自定）", 3, "custom-body")
        .section("custom", 4, "raw-body")
        .render();

    assert!(rendered.contains("## 角色定位"));
    assert!(rendered.contains("## 项目指令（AGENTS.md）"));
    assert!(rendered.contains("## 项目指令（自定）"));
    assert!(rendered.contains("## custom"));
}

// ---- AGENTS.md 的读取与向上发现 ----
#[test]
fn instruction_file_reads_agents_md_from_directory() {
    let dir = tempdir();
    write_file(&dir.path().join("AGENTS.md"), "# 规则\n- 先读再写");

    let rendered = PromptBuilder::new().instruction_file(dir.path()).render();
    assert!(rendered.starts_with("## 项目指令（AGENTS.md）"));
    assert!(rendered.contains("- 先读再写"));
}

#[test]
fn instruction_file_accepts_explicit_file_path() {
    let dir = tempdir();
    let path = dir.path().join("AGENTS.md");
    write_file(&path, "explicit-body");

    let rendered = PromptBuilder::new().instruction_file(&path).render();
    assert!(rendered.contains("explicit-body"));
}

#[test]
fn missing_instruction_file_is_skipped() {
    let dir = tempdir();
    let missing = dir.path().join("does-not-exist").join("AGENTS.md");
    assert_eq!(PromptBuilder::new().instruction_file(&missing).render(), "");
    assert_eq!(
        PromptBuilder::new()
            .instruction_file(&dir.path().join("nope"))
            .render(),
        ""
    );
}

#[test]
fn whitespace_only_instruction_file_is_skipped() {
    let dir = tempdir();
    write_file(&dir.path().join("AGENTS.md"), "   \n\t\n  ");
    assert_eq!(
        PromptBuilder::new().instruction_file(dir.path()).render(),
        ""
    );
}

#[test]
fn discover_instructions_joins_files_from_root_to_cwd() {
    let dir = tempdir();
    let nested = dir.path().join("workspace").join("crate");
    fs::create_dir_all(&nested).expect("create nested dirs");
    write_file(&dir.path().join("AGENTS.md"), "root-rule");
    write_file(&nested.join("AGENTS.md"), "crate-rule");

    let rendered = PromptBuilder::new().discover_instructions(&nested).render();
    let root = rendered.find("root-rule").expect("root rule");
    let crate_rule = rendered.find("crate-rule").expect("crate rule");
    assert!(
        root < crate_rule,
        "root instructions must come first: {rendered}"
    );
}

#[test]
fn discover_instructions_respects_depth_limit() {
    let dir = tempdir();
    write_file(&dir.path().join("AGENTS.md"), "root-rule");

    // 根目录在 cwd 之上 8 层：超出 MAX_INSTRUCTION_DEPTH，不应被读到。
    let mut deep = dir.path().to_path_buf();
    for _ in 0..MAX_INSTRUCTION_DEPTH {
        deep = deep.join("level");
        fs::create_dir_all(&deep).expect("create deep dir");
    }
    assert_eq!(
        PromptBuilder::new().discover_instructions(&deep).render(),
        "",
        "root is beyond {MAX_INSTRUCTION_DEPTH} levels"
    );

    // 根目录在 cwd 之上 6 层：在限制内，应被读到。
    let mut shallow = dir.path().to_path_buf();
    for _ in 0..(MAX_INSTRUCTION_DEPTH - 2) {
        shallow = shallow.join("level");
        fs::create_dir_all(&shallow).expect("create shallow dir");
    }
    let rendered = PromptBuilder::new()
        .discover_instructions(&shallow)
        .render();
    assert!(rendered.contains("root-rule"));
}

// ---- 截断与 UTF-8 边界 ----
#[test]
fn long_instruction_file_is_truncated() {
    let dir = tempdir();
    write_file(
        &dir.path().join("AGENTS.md"),
        &"x".repeat(MAX_INSTRUCTION_BYTES + 100),
    );

    let rendered = PromptBuilder::new().instruction_file(dir.path()).render();
    assert!(rendered.ends_with("[truncated]"));
    assert_eq!(rendered.matches('x').count(), MAX_INSTRUCTION_BYTES);
}

#[test]
fn instruction_file_exactly_at_limit_is_not_truncated() {
    let dir = tempdir();
    write_file(
        &dir.path().join("AGENTS.md"),
        &"b".repeat(MAX_INSTRUCTION_BYTES),
    );

    let rendered = PromptBuilder::new().instruction_file(dir.path()).render();
    assert!(!rendered.contains("[truncated]"));
    assert_eq!(rendered.matches('b').count(), MAX_INSTRUCTION_BYTES);
}

#[test]
fn truncation_keeps_utf8_boundary() {
    let dir = tempdir();
    // 3000 个汉字 = 9000 字节；8192 字节落在汉字中间，必须回退到字符边界。
    write_file(&dir.path().join("AGENTS.md"), &"汉".repeat(3000));

    let rendered = PromptBuilder::new().instruction_file(dir.path()).render();
    assert!(rendered.contains("[truncated]"));
    assert!(
        !rendered.contains('\u{fffd}'),
        "truncation split a UTF-8 character: {rendered}"
    );
    assert_eq!(rendered.matches('汉').count(), MAX_INSTRUCTION_BYTES / 3);
}

// ---- 时间换算（civil_from_days / 星期）----
#[test]
fn time_context_formats_known_instant() {
    // 2026-12-02 14:30 UTC，东八区 = 22:30 周三。
    assert_eq!(
        time_context(1_796_221_800_000, 480),
        "现在是 2026-12-02 22:30（周三）"
    );
}

#[test]
fn time_context_handles_leap_day() {
    // 2024-02-29 04:00 UTC，东八区 = 12:00 周四。
    assert_eq!(
        time_context(1_709_179_200_000, 480),
        "现在是 2024-02-29 12:00（周四）"
    );
}

#[test]
fn time_context_handles_year_boundary_in_both_directions() {
    // 2024-12-31 18:00 UTC，+08:00 = 2025-01-01 02:00 周三。
    assert_eq!(
        time_context(1_735_668_000_000, 480),
        "现在是 2025-01-01 02:00（周三）"
    );
    // 2025-01-01 02:00 UTC，-05:00 = 2024-12-31 21:00 周二。
    assert_eq!(
        time_context(1_735_696_800_000, -300),
        "现在是 2024-12-31 21:00（周二）"
    );
}

#[test]
fn civil_from_days_matches_epoch_and_weekday() {
    assert_eq!(time_context(0, 0), "现在是 1970-01-01 00:00（周四）");

    let parts = TimeParts::from_unix_ms(0, 0);
    assert_eq!((parts.year, parts.month, parts.day), (1970, 1, 1));
    assert_eq!(parts.weekday, Weekday::Thursday);
    assert_eq!(Weekday::from_days_since_epoch(0).as_chinese(), "周四");
    assert_eq!(Weekday::from_days_since_epoch(4).as_chinese(), "周一");
    assert_eq!(Weekday::from_days_since_epoch(-1).as_chinese(), "周三");
}

// ---- 系统提示上下文（只含稳定内容）----
#[test]
fn with_context_builds_only_stable_sections() {
    let extra = vec![
        "补充一".to_string(),
        "   ".to_string(),
        "补充二".to_string(),
    ];
    let ctx = PromptContext {
        cwd: Path::new("C:\\work\\demo"),
        now: TimeParts::from_unix_ms(1_796_221_800_000, 480),
        persona: Some("你是 Drust"),
        extra: &extra,
    };

    let rendered = PromptBuilder::new().with_context(&ctx).render();
    assert!(rendered.contains("## 角色定位"));
    assert!(rendered.contains("你是 Drust"));
    assert!(rendered.contains("## 补充说明"));
    assert!(rendered.contains("补充一\n\n补充二"));
    // 工作目录与本地时间属于易变上下文，不能再进系统提示。
    assert!(!rendered.contains("工作环境"), "不应有环境段: {rendered}");
    assert!(!rendered.contains("2026-12-02"), "不应含时间: {rendered}");
    assert!(
        !rendered.contains("C:\\work\\demo"),
        "不应含工作目录: {rendered}"
    );

    let persona = rendered.find("角色定位").expect("persona");
    let extra_at = rendered.find("补充说明").expect("extra");
    assert!(persona < extra_at, "unexpected order: {rendered}");
}

#[test]
fn with_context_without_persona_or_extra_renders_empty() {
    let ctx = PromptContext {
        cwd: Path::new("C:\\work\\demo"),
        now: TimeParts::from_unix_ms(0, 0),
        persona: None,
        extra: &[],
    };
    assert_eq!(PromptBuilder::new().with_context(&ctx).render(), "");
}

#[test]
fn render_is_byte_stable_and_excludes_volatile_context() {
    let extra = vec!["请用中文回答".to_string()];
    let ctx = PromptContext {
        cwd: Path::new("C:\\work\\demo"),
        now: TimeParts::from_unix_ms(1_796_221_800_000, 480),
        persona: Some("你是 Drust"),
        extra: &extra,
    };
    let builder = PromptBuilder::new().with_context(&ctx);
    let first = builder.render();
    let second = builder.render();
    assert_eq!(
        first, second,
        "render 必须逐字节稳定: {first:?} vs {second:?}"
    );
    assert!(!first.contains("2026"), "渲染结果不应包含年份: {first}");
    assert!(
        !first.contains("C:\\work\\demo"),
        "渲染结果不应包含工作目录: {first}"
    );
    assert!(!first.contains("现在"), "渲染结果不应包含时间: {first}");
}

// ---- 易变运行时上下文 ----
#[test]
fn runtime_context_renders_fixed_format() {
    let extra = vec!["第一条".to_string(), "  ".to_string(), "第二条".to_string()];
    let ctx = RuntimeContext {
        cwd: "D:\\Code\\deeprusting",
        now: TimeParts::from_unix_ms(1_796_221_800_000, 480),
        extra: &extra,
    };
    assert_eq!(
        render_runtime_context(&ctx),
        concat!(
            "Current working directory: D:\\Code\\deeprusting\n",
            "Local time: 2026-12-02 22:30 (周三)\n",
            "- 第一条\n",
            "- 第二条",
        )
    );
}

#[test]
fn runtime_context_without_extra_has_no_list_lines() {
    let ctx = RuntimeContext {
        cwd: "C:\\work\\demo",
        now: TimeParts::from_unix_ms(0, 0),
        extra: &[],
    };
    assert_eq!(
        render_runtime_context(&ctx),
        "Current working directory: C:\\work\\demo\nLocal time: 1970-01-01 00:00 (周四)"
    );
}

#[test]
fn runtime_context_reflects_different_times() {
    let early = RuntimeContext {
        cwd: "C:\\work\\demo",
        now: TimeParts::from_unix_ms(0, 0),
        extra: &[],
    };
    let late = RuntimeContext {
        cwd: "C:\\work\\demo",
        now: TimeParts::from_unix_ms(3_600_000, 0),
        extra: &[],
    };
    assert_ne!(
        render_runtime_context(&early),
        render_runtime_context(&late)
    );
}
