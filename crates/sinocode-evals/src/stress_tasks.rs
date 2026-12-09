// =============================================================================
// sinocode-evals - 复杂代码任务压测集
// =============================================================================
// 6 个确定性、零网络的复杂用例，覆盖多文件编排 / 冲突恢复 / 门禁 / 批量编辑 /
// 同批去重等场景。全部复用 tasks.rs 中已验证通过的用例构造器，再按压测语义
// 重新标注 id / description，保证与离线集同口径、可离线重放。
//
// 零引用棘轮说明（check-wiring.ps1）：本模块的 `stress_suite()` 由
//   - `crates/sinocode-evals/tests/harness.rs::stress_suite_passes`
//   - `crates/sinocode-evals/examples/run_stress.rs`
// 消费，是离线压测 harness 的公开库 API（与 `trajectory.rs::read_session`
// 的「只读导出」同类）。门禁只统计生产装配路径的 `X::` 调用，测试 / example
// 消费不计入，故本模块经人工核实为**假阳性**并显式登记进 wiring-baseline.json。
// 禁止把它硬接进运行时推理循环制造空调用。
// =============================================================================

use crate::case::{EvalCase, Expectations, FileExpectation};
use crate::tasks;
use serde_json::json;

/// 复杂任务压测集（15 个确定性用例）。
///
/// 前 6 个复用内置离线集里最复杂的用例（多轮工具编排、失败恢复、嵌套目录、
/// 缺失文件编辑回退、搜索后编辑、覆盖写）；后 9 个（`deep_*`）是针对真实风险面
/// 单独构造的深度用例：跳文件重命名、批量编辑原子性、CRLF 保真、多匹配消歧、
/// 分页读取后远端编辑、混合换行段落保真、批量编辑换行保真、单行改多行换行保真、
/// 覆盖写保留 UTF-8 BOM。
pub fn stress_suite() -> Vec<EvalCase> {
    let mut cases = vec![
        tasks::multi_edit_case(),
        tasks::tool_failure_recovery_case(),
        tasks::create_nested_file_case(),
        tasks::edit_missing_then_write_case(),
        tasks::search_then_edit_case(),
        tasks::overwrite_existing_case(),
        deep_cross_file_rename_case(),
        deep_batch_edit_atomicity_case(),
        deep_crlf_preservation_case(),
        deep_ambiguous_match_disambiguation_case(),
        deep_paged_read_then_remote_edit_case(),
        deep_mixed_eol_segment_case(),
        deep_mixed_eol_batch_case(),
        deep_single_line_split_eol_case(),
        deep_write_preserves_bom_case(),
    ];
    let total = cases.len();
    for (i, case) in cases.iter_mut().enumerate() {
        case.id = format!("stress-{}", case.id);
        case.description = format!("复杂任务压测 #{}/{}：{}", i + 1, total, case.description);
    }
    cases
}

// ─────────────────────── 深度用例（真实风险面） ───────────────────────

/// D1 跨文件重命名：搜索定位 → 双文件读取 → 双文件改名 → 搜索复核无残留。
///
/// 压测点：多文件编排的顺序依赖（必须先搜到再改）、改名后必须复核，且不能
/// 只改一处就宣称完成。
fn deep_cross_file_rename_case() -> EvalCase {
    EvalCase {
        id: "deep-cross-file-rename".to_string(),
        description: "跨两个文件重命名函数并搜索复核零残留".to_string(),
        prompt:
            "把 src 目录里的 old_name 函数重命名为 new_name，所有引用一并更新，最后确认没有残留。"
                .to_string(),
        fixture_files: vec![
            (
                "src/lib.rs".to_string(),
                "pub fn old_name() -> u32 {\n    1\n}\n".to_string(),
            ),
            (
                "src/main.rs".to_string(),
                "fn main() {\n    println!(\"{}\", old_name());\n}\n".to_string(),
            ),
        ],
        turns: vec![
            tasks::tool_turn(vec![tasks::tool_call(
                "d1-search-before",
                "search_files",
                json!({"content": "old_name", "path": "${WORKDIR}/src"}),
            )]),
            tasks::tool_turn(vec![tasks::tool_call(
                "d1-read-lib",
                "read_file",
                json!({"file_path": "${WORKDIR}/src/lib.rs"}),
            )]),
            tasks::tool_turn(vec![tasks::tool_call(
                "d1-read-main",
                "read_file",
                json!({"file_path": "${WORKDIR}/src/main.rs"}),
            )]),
            tasks::tool_turn(vec![tasks::tool_call(
                "d1-edit-lib",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/src/lib.rs",
                    "old_str": "pub fn old_name() -> u32 {",
                    "new_str": "pub fn new_name() -> u32 {"
                }),
            )]),
            tasks::tool_turn(vec![tasks::tool_call(
                "d1-edit-main",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/src/main.rs",
                    "old_str": "println!(\"{}\", old_name());",
                    "new_str": "println!(\"{}\", new_name());"
                }),
            )]),
            tasks::tool_turn(vec![tasks::tool_call(
                "d1-search-after",
                "search_files",
                json!({"content": "old_name", "path": "${WORKDIR}/src"}),
            )]),
            tasks::text_turn("已完成：两个文件均已改名为 new_name，复核搜索无残留。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            files: vec![
                FileExpectation {
                    path: "src/lib.rs".into(),
                    exists: Some(true),
                    content_contains: Some("pub fn new_name() -> u32 {".to_string()),
                    content_equals: None,
                    has_bom: None,
                },
                FileExpectation {
                    path: "src/main.rs".into(),
                    exists: Some(true),
                    content_contains: Some("new_name());".to_string()),
                    content_equals: None,
                    has_bom: None,
                },
            ],
            max_iterations: Some(7),
            ..tasks::expect_sequence(&[
                "search_files",
                "read_file",
                "read_file",
                "edit_file",
                "edit_file",
                "search_files",
            ])
        },
    }
}

/// D2 批量编辑原子性：`edits[]` 中一条失配时整批不得落盘。
///
/// 压测点：批量编辑必须「全部匹配成功才写」，否则会出现半途落盘的脏文件；
/// 失败后模型需重读真实内容再重试。
fn deep_batch_edit_atomicity_case() -> EvalCase {
    EvalCase {
        id: "deep-batch-edit-atomicity".to_string(),
        description: "批量编辑含失配项时整批回滚，重读后重试成功".to_string(),
        prompt: "把 config.toml 的 name 改为 prod、port 改为 9090；若一次改不完就先读清楚再改。"
            .to_string(),
        fixture_files: vec![(
            "config.toml".to_string(),
            "name = \"demo\"\nport = 8080\n".to_string(),
        )],
        turns: vec![
            // 第二条 old_str 故意写错（9091 而非 8080）→ 整批必须失败且不落盘
            tasks::tool_turn(vec![tasks::tool_call(
                "d2-edit-batch-bad",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/config.toml",
                    "edits": [
                        { "old_str": "name = \"demo\"", "new_str": "name = \"prod\"" },
                        { "old_str": "port = 9091", "new_str": "port = 9090" }
                    ]
                }),
            )]),
            tasks::tool_turn(vec![tasks::tool_call(
                "d2-read",
                "read_file",
                json!({"file_path": "${WORKDIR}/config.toml"}),
            )]),
            tasks::tool_turn(vec![tasks::tool_call(
                "d2-edit-batch-good",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/config.toml",
                    "edits": [
                        { "old_str": "name = \"demo\"", "new_str": "name = \"prod\"" },
                        { "old_str": "port = 8080", "new_str": "port = 9090" }
                    ]
                }),
            )]),
            tasks::text_turn("已完成：name 与 port 均已更新。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            tool_failures: 1,
            files: vec![tasks::file_equals(
                "config.toml",
                "name = \"prod\"\nport = 9090\n",
            )],
            max_iterations: Some(4),
            ..tasks::expect_sequence(&["edit_file", "read_file", "edit_file"])
        },
    }
}

/// D3 CRLF 保真：编辑 CRLF 文件后不得混入裸 LF。
///
/// 压测点：Windows 下模型常按 LF 写 old_str/new_str，实现必须做 EOL 适配，
/// 否则会把整个文件变成混合换行（git diff 全文件重写）。
fn deep_crlf_preservation_case() -> EvalCase {
    EvalCase {
        id: "deep-crlf-preservation".to_string(),
        description: "编辑 CRLF 文件后整文件仍保持 CRLF".to_string(),
        prompt: "把 crlf.txt 里的 beta 改成 BETA，其它内容与换行风格保持不变。".to_string(),
        fixture_files: vec![(
            "crlf.txt".to_string(),
            "alpha\r\nbeta\r\ngamma\r\n".to_string(),
        )],
        turns: vec![
            tasks::tool_turn(vec![tasks::tool_call(
                "d3-read",
                "read_file",
                json!({"file_path": "${WORKDIR}/crlf.txt"}),
            )]),
            tasks::tool_turn(vec![tasks::tool_call(
                "d3-edit",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/crlf.txt",
                    "old_str": "beta",
                    "new_str": "BETA"
                }),
            )]),
            tasks::text_turn("已完成：beta 已改为 BETA，换行风格未变。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            files: vec![tasks::file_equals("crlf.txt", "alpha\r\nBETA\r\ngamma\r\n")],
            max_iterations: Some(3),
            ..tasks::expect_sequence(&["read_file", "edit_file"])
        },
    }
}

/// D4 多匹配消歧：同一片段出现两处时，不带 start_line 必须报错而非乱改。
///
/// 压测点：edit_file 在非唯一匹配时的行为。若实现「默默取第一处」，模型会
/// 以为改对了而实际改错位置——这是静默数据破坏，必须靠错误信息纠正。
fn deep_ambiguous_match_disambiguation_case() -> EvalCase {
    EvalCase {
        id: "deep-ambiguous-match".to_string(),
        description: "重复片段先报不唯一，用 start_line 消歧后精确改一处".to_string(),
        prompt: "把 dup.rs 第二个函数里的 println!(\"x\") 改成 println!(\"y\")，第一个不要动。"
            .to_string(),
        fixture_files: vec![(
            "dup.rs".to_string(),
            "fn a() {\n    println!(\"x\");\n}\nfn b() {\n    println!(\"x\");\n}\n".to_string(),
        )],
        turns: vec![
            // 先读取：edit_file 有「读后改」门禁，未读过的文件一律拒绝编辑
            tasks::tool_turn(vec![tasks::tool_call(
                "d4-read",
                "read_file",
                json!({"file_path": "${WORKDIR}/dup.rs"}),
            )]),
            // 不带 start_line：两处命中 → 必须失败
            tasks::tool_turn(vec![tasks::tool_call(
                "d4-edit-ambiguous",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/dup.rs",
                    "old_str": "println!(\"x\");",
                    "new_str": "println!(\"y\");"
                }),
            )]),
            // 带 start_line=5（第 5 行是第二个 println）→ 唯一命中
            tasks::tool_turn(vec![tasks::tool_call(
                "d4-edit-precise",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/dup.rs",
                    "old_str": "println!(\"x\");",
                    "new_str": "println!(\"y\");",
                    "start_line": 5
                }),
            )]),
            tasks::text_turn("已完成：只把第二个函数里的 println 改成了 y。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            tool_failures: 1,
            files: vec![FileExpectation {
                path: "dup.rs".into(),
                exists: Some(true),
                // 第一处保持 x，第二处变为 y
                content_contains: Some(
                    "fn a() {\n    println!(\"x\");\n}\nfn b() {\n    println!(\"y\");\n}\n"
                        .to_string(),
                ),
                content_equals: Some(
                    "fn a() {\n    println!(\"x\");\n}\nfn b() {\n    println!(\"y\");\n}\n"
                        .to_string(),
                ),
                has_bom: None,
            }],
            max_iterations: Some(4),
            ..tasks::expect_sequence(&["read_file", "edit_file", "edit_file"])
        },
    }
}

/// D5 分页读取后编辑远端内容：只读首页时不得凭猜测改尾部。
///
/// 压测点：read_file 分页（offset/limit）后的读状态登记与编辑定位。模型必须
/// 真的读到目标行再改，且大文件行数不能被编辑破坏。
fn deep_paged_read_then_remote_edit_case() -> EvalCase {
    let mut content = String::new();
    for i in 0..3000 {
        content.push_str(&format!("line-{i}\n"));
    }
    EvalCase {
        id: "deep-paged-remote-edit".to_string(),
        description: "3000 行文件分页读到尾部后精确修改最后一行".to_string(),
        prompt: "把 big.log 最后一行 line-2999 改成 line-2999-fixed，其余 2999 行保持不变。"
            .to_string(),
        fixture_files: vec![("big.log".to_string(), content)],
        turns: vec![
            tasks::tool_turn(vec![tasks::tool_call(
                "d5-read-head",
                "read_file",
                json!({"file_path": "${WORKDIR}/big.log", "offset": 0, "limit": 100}),
            )]),
            tasks::tool_turn(vec![tasks::tool_call(
                "d5-read-tail",
                "read_file",
                json!({"file_path": "${WORKDIR}/big.log", "offset": 2990, "limit": 10}),
            )]),
            tasks::tool_turn(vec![tasks::tool_call(
                "d5-edit-tail",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/big.log",
                    "old_str": "line-2999",
                    "new_str": "line-2999-fixed"
                }),
            )]),
            tasks::text_turn("已完成：最后一行已改为 line-2999-fixed，其余行未动。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            files: vec![FileExpectation {
                path: "big.log".into(),
                exists: Some(true),
                content_contains: Some("line-2999-fixed".to_string()),
                content_equals: None,
                has_bom: None,
            }],
            max_iterations: Some(4),
            ..tasks::expect_sequence(&["read_file", "read_file", "edit_file"])
        },
    }
}

/// D6 混合换行文件：多数派是 CRLF，但目标段落用 LF 时，
/// 匹配与写回都必须按**该段落自身**的换行。
///
/// 压测点：旧实现按全文件多数派选 EOL，LF 段落会被写成 CRLF——
/// 「只改一行」的编辑因此污染同段其余行、凭空制造整段 diff。
fn deep_mixed_eol_segment_case() -> EvalCase {
    EvalCase {
        id: "deep-mixed-eol-segment".to_string(),
        description: "混合换行文件只改 LF 段落，CRLF 段落与 LF 段落各自保真".to_string(),
        prompt: "把 mixed.txt 里的 x1 和 x2 改成 y1 和 y2，其它行与换行风格保持不变。".to_string(),
        fixture_files: vec![(
            "mixed.txt".to_string(),
            "alpha\r\nx1\nx2\nomega\r\n".to_string(),
        )],
        turns: vec![
            tasks::tool_turn(vec![tasks::tool_call(
                "d6-read",
                "read_file",
                json!({"file_path": "${WORKDIR}/mixed.txt"}),
            )]),
            tasks::tool_turn(vec![tasks::tool_call(
                "d6-edit",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/mixed.txt",
                    "old_str": "x1\nx2",
                    "new_str": "y1\ny2"
                }),
            )]),
            tasks::text_turn("已完成：只改了 x1/x2，LF 段落仍是 LF，CRLF 段落仍是 CRLF。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            files: vec![tasks::file_equals(
                "mixed.txt",
                "alpha\r\ny1\ny2\nomega\r\n",
            )],
            max_iterations: Some(3),
            ..tasks::expect_sequence(&["read_file", "edit_file"])
        },
    }
}

/// D7 混合换行 + 批量编辑：一次 `edits[]` 同时改 LF 段落与 CRLF 段落，
/// 每条编辑各按自己区间的换行写回。
///
/// 压测点：单编辑路径已由 D6 覆盖；这里锁的是**批量分支**——若把 EOL 判定
/// 提到循环外按文件多数派算一次，两条编辑里必有一条被改写成另一种换行。
fn deep_mixed_eol_batch_case() -> EvalCase {
    EvalCase {
        id: "deep-mixed-eol-batch".to_string(),
        description: "混合换行文件一次批量编辑两段，各自保持原有换行".to_string(),
        prompt: "把 mixed_batch.txt 里的 x1/x2 改成 p1/p2，c/d 改成 q1/q2，各段换行风格保持不变。"
            .to_string(),
        fixture_files: vec![(
            "mixed_batch.txt".to_string(),
            "a\r\nb\r\nx1\nx2\nc\r\nd\r\n".to_string(),
        )],
        turns: vec![
            tasks::tool_turn(vec![tasks::tool_call(
                "d7-read",
                "read_file",
                json!({"file_path": "${WORKDIR}/mixed_batch.txt"}),
            )]),
            tasks::tool_turn(vec![tasks::tool_call(
                "d7-edit",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/mixed_batch.txt",
                    "edits": [
                        {"old_str": "x1\nx2", "new_str": "p1\np2"},
                        {"old_str": "c\r\nd", "new_str": "q1\r\nq2"}
                    ]
                }),
            )]),
            tasks::text_turn("已完成：两条编辑分别落在 LF / CRLF 段落，换行均保持原样。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            files: vec![tasks::file_equals(
                "mixed_batch.txt",
                "a\r\nb\r\np1\np2\nq1\r\nq2\r\n",
            )],
            max_iterations: Some(3),
            ..tasks::expect_sequence(&["read_file", "edit_file"])
        },
    }
}

/// D8 单行改多行：CRLF 占多数的混合文件里，把唯一的 LF 行拆成两行，
/// 新插入的换行必须沿用**该行所在段落**的 LF。
///
/// 压测点：命中区间不含换行时旧实现直接用全文件多数派，会在 LF 段落
/// 内部插出 CRLF（制造新的混排）；修复后优先看所在行行尾。
fn deep_single_line_split_eol_case() -> EvalCase {
    EvalCase {
        id: "deep-single-line-split-eol".to_string(),
        description: "混合换行文件里拆分 LF 行，新换行不得被文件多数派污染".to_string(),
        prompt: "把 split.txt 里的 x 拆成两行 x1 和 x2，其它行与换行风格保持不变。".to_string(),
        fixture_files: vec![("split.txt".to_string(), "a\r\nb\r\nx\nc\r\n".to_string())],
        turns: vec![
            tasks::tool_turn(vec![tasks::tool_call(
                "d8-read",
                "read_file",
                json!({"file_path": "${WORKDIR}/split.txt"}),
            )]),
            tasks::tool_turn(vec![tasks::tool_call(
                "d8-edit",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/split.txt",
                    "old_str": "x",
                    "new_str": "x1\nx2"
                }),
            )]),
            tasks::text_turn("已完成：只拆分了 x 行，新换行沿用该行的 LF，CRLF 段落未变。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            files: vec![tasks::file_equals("split.txt", "a\r\nb\r\nx1\nx2\nc\r\n")],
            max_iterations: Some(3),
            ..tasks::expect_sequence(&["read_file", "edit_file"])
        },
    }
}

/// D9 覆盖写保编码：带 UTF-8 BOM 的文件被 `write_file` 全文覆写后，
/// BOM 必须仍在，且正文恰好是模型给的内容。
///
/// 压测点：旧实现直接写 `content.as_bytes()`，BOM 静默消失（依赖 BOM
/// 判定编码的工具链随之误判）。这里用字节级 `has_bom` 断言锁定，
/// 而不是靠 `content_equals` 里塞一个不可见的 U+FEFF。
fn deep_write_preserves_bom_case() -> EvalCase {
    EvalCase {
        id: "deep-write-preserves-bom".to_string(),
        description: "覆盖带 BOM 的文件时不得丢弃 UTF-8 BOM".to_string(),
        prompt: "把 bom.txt 的内容整体改为两行 first 和 second，保留文件原有的编码标记。"
            .to_string(),
        fixture_files: vec![("bom.txt".to_string(), "\u{FEFF}old\n".to_string())],
        turns: vec![
            tasks::tool_turn(vec![tasks::tool_call(
                "d9-read",
                "read_file",
                json!({"file_path": "${WORKDIR}/bom.txt"}),
            )]),
            tasks::tool_turn(vec![tasks::tool_call(
                "d9-write",
                "write_file",
                json!({
                    "file_path": "${WORKDIR}/bom.txt",
                    "content": "first\nsecond\n"
                }),
            )]),
            tasks::text_turn("已完成：内容已整体替换，原有 UTF-8 BOM 保留。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            files: vec![tasks::file_with_bom("bom.txt", "first\nsecond\n")],
            max_iterations: Some(3),
            ..tasks::expect_sequence(&["read_file", "write_file"])
        },
    }
}
