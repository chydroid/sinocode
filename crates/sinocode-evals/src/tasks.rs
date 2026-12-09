// =============================================================================
// sinocode-evals - 内置离线任务集
// =============================================================================
// 全部确定性、零网络：ScriptedProvider 预置每轮响应，真实 AgentLoop 执行真实
// 文件工具。新增任务只需在此追加 EvalCase。
// =============================================================================

use crate::case::{EvalCase, Expectations, FileExpectation, ScriptedToolCall, ScriptedTurn};
use serde_json::json;

/// 内置离线任务集（12 个确定性用例，覆盖读/写/改/搜/列目录/失败恢复）
pub fn offline_suite() -> Vec<EvalCase> {
    vec![
        create_then_read_case(),
        tool_failure_recovery_case(),
        edit_file_case(),
        multi_edit_case(),
        search_then_edit_case(),
        list_directory_case(),
        create_nested_file_case(),
        edit_missing_then_write_case(),
        unknown_tool_rejected_case(),
        no_tool_answer_case(),
        read_large_file_case(),
        overwrite_existing_case(),
    ]
}

// ─────────────────────────── 构造辅助 ───────────────────────────

pub(crate) fn tool_call(id: &str, name: &str, arguments: serde_json::Value) -> ScriptedToolCall {
    ScriptedToolCall {
        id: id.to_string(),
        name: name.to_string(),
        arguments,
    }
}

pub(crate) fn tool_turn(calls: Vec<ScriptedToolCall>) -> ScriptedTurn {
    ScriptedTurn {
        text: String::new(),
        tool_calls: calls,
        prompt_tokens: 110,
        completion_tokens: 30,
    }
}

pub(crate) fn text_turn(text: &str) -> ScriptedTurn {
    ScriptedTurn {
        text: text.to_string(),
        tool_calls: vec![],
        prompt_tokens: 140,
        completion_tokens: 50,
    }
}

pub(crate) fn file_equals(path: &str, content: &str) -> FileExpectation {
    FileExpectation {
        path: path.into(),
        exists: Some(true),
        content_contains: None,
        content_equals: Some(content.to_string()),
        has_bom: None,
    }
}

/// 期望文件带 UTF-8 BOM，且正文（剔除 BOM 后）恰好等于 `content`。
///
/// 用于锁定「覆盖既有文件不得丢 BOM」：单靠 `file_equals` 无法表达，
/// 因为 `read_to_string` 会把 BOM 当普通字符读进来。
pub(crate) fn file_with_bom(path: &str, content: &str) -> FileExpectation {
    FileExpectation {
        path: path.into(),
        exists: Some(true),
        content_contains: None,
        content_equals: Some(format!("\u{FEFF}{content}")),
        has_bom: Some(true),
    }
}

/// 期望 Done 且工具序列精确匹配的通用断言
pub(crate) fn expect_sequence(sequence: &[&str]) -> Expectations {
    Expectations {
        expect_done: true,
        tool_sequence: sequence.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

/// 任务 1：创建文件 → 读取确认（单工具往返的双工具版本）
pub fn create_then_read_case() -> EvalCase {
    EvalCase {
        id: "fs-create-then-read".to_string(),
        description: "创建 hello.txt 并读回确认".to_string(),
        prompt: "请在当前工作目录创建文件 hello.txt，内容恰好为 hello evals 加一个换行，然后用 read_file 读回确认内容。".to_string(),
        fixture_files: vec![],
        turns: vec![
            ScriptedTurn {
                text: String::new(),
                tool_calls: vec![ScriptedToolCall {
                    id: "call-write-1".to_string(),
                    name: "write_file".to_string(),
                    arguments: json!({
                        "file_path": "${WORKDIR}/hello.txt",
                        "content": "hello evals\n"
                    }),
                }],
                prompt_tokens: 120,
                completion_tokens: 40,
            },
            ScriptedTurn {
                text: String::new(),
                tool_calls: vec![ScriptedToolCall {
                    id: "call-read-1".to_string(),
                    name: "read_file".to_string(),
                    arguments: json!({
                        "file_path": "${WORKDIR}/hello.txt"
                    }),
                }],
                prompt_tokens: 130,
                completion_tokens: 30,
            },
            ScriptedTurn {
                text: "已完成：hello.txt 已创建，读回内容为 hello evals，与要求一致。".to_string(),
                tool_calls: vec![],
                prompt_tokens: 140,
                completion_tokens: 60,
            },
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            expect_done: true,
            expect_error_contains: None,
            tool_sequence: vec!["write_file".to_string(), "read_file".to_string()],
            tool_failures: 0,
            files: vec![FileExpectation {
                path: "hello.txt".into(),
                exists: Some(true),
                content_contains: None,
                content_equals: Some("hello evals\n".to_string()),
                has_bom: None,
            }],
            max_iterations: Some(3),
            min_total_tokens: Some(400),
        },
    }
}

/// 任务 2：工具失败恢复（读取不存在文件 → 收到错误 → 创建文件 → 正常结束）
pub fn tool_failure_recovery_case() -> EvalCase {
    EvalCase {
        id: "fs-tool-failure-recovery".to_string(),
        description: "首次读取不存在文件失败，随后创建并恢复任务".to_string(),
        prompt: "先读取工作目录中的 notes.txt；如果不存在就创建它，内容为 recovered 加换行。"
            .to_string(),
        fixture_files: vec![],
        turns: vec![
            ScriptedTurn {
                text: String::new(),
                tool_calls: vec![ScriptedToolCall {
                    id: "call-read-missing".to_string(),
                    name: "read_file".to_string(),
                    arguments: json!({
                        "file_path": "${WORKDIR}/notes.txt"
                    }),
                }],
                prompt_tokens: 100,
                completion_tokens: 30,
            },
            ScriptedTurn {
                text: String::new(),
                tool_calls: vec![ScriptedToolCall {
                    id: "call-write-recover".to_string(),
                    name: "write_file".to_string(),
                    arguments: json!({
                        "file_path": "${WORKDIR}/notes.txt",
                        "content": "recovered\n"
                    }),
                }],
                prompt_tokens: 110,
                completion_tokens: 40,
            },
            ScriptedTurn {
                text: "notes.txt 原本不存在，已按错误反馈创建该文件，任务已完成。".to_string(),
                tool_calls: vec![],
                prompt_tokens: 120,
                completion_tokens: 50,
            },
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            expect_done: true,
            expect_error_contains: None,
            tool_sequence: vec!["read_file".to_string(), "write_file".to_string()],
            tool_failures: 1,
            files: vec![FileExpectation {
                path: "notes.txt".into(),
                exists: Some(true),
                content_contains: None,
                content_equals: Some("recovered\n".to_string()),
                has_bom: None,
            }],
            max_iterations: Some(3),
            min_total_tokens: Some(300),
        },
    }
}

/// 任务 3：读取后精确替换（edit_file 的 old_str 逐字匹配）
pub fn edit_file_case() -> EvalCase {
    EvalCase {
        id: "fs-edit-file".to_string(),
        description: "读取 app.rs 后把 println 文案替换为新值".to_string(),
        prompt: "读取 app.rs，把 println!(\"old\") 改成 println!(\"new\")，不要动其它内容。"
            .to_string(),
        fixture_files: vec![(
            "app.rs".to_string(),
            "fn main() {\n    println!(\"old\");\n}\n".to_string(),
        )],
        turns: vec![
            tool_turn(vec![tool_call(
                "call-read-app",
                "read_file",
                json!({"file_path": "${WORKDIR}/app.rs"}),
            )]),
            tool_turn(vec![tool_call(
                "call-edit-app",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/app.rs",
                    "old_str": "println!(\"old\");",
                    "new_str": "println!(\"new\");"
                }),
            )]),
            text_turn("已完成：仅替换了 println 文案，其余内容未改动。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            files: vec![file_equals(
                "app.rs",
                "fn main() {\n    println!(\"new\");\n}\n",
            )],
            max_iterations: Some(3),
            ..expect_sequence(&["read_file", "edit_file"])
        },
    }
}

/// 任务 4：同一文件多处不相邻替换，一次 edit_file 批量提交
pub fn multi_edit_case() -> EvalCase {
    EvalCase {
        id: "fs-multi-edit".to_string(),
        description: "对 config.toml 一次提交两条独立替换".to_string(),
        prompt: "把 config.toml 里的端口改为 9090，name 改为 prod。".to_string(),
        fixture_files: vec![(
            "config.toml".to_string(),
            "name = \"demo\"\nport = 8080\n".to_string(),
        )],
        turns: vec![
            tool_turn(vec![tool_call(
                "call-edit-batch",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/config.toml",
                    "edits": [
                        { "old_str": "name = \"demo\"", "new_str": "name = \"prod\"" },
                        { "old_str": "port = 8080", "new_str": "port = 9090" }
                    ]
                }),
            )]),
            text_turn("已完成：端口与 name 均已更新。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            files: vec![file_equals("config.toml", "name = \"prod\"\nport = 9090\n")],
            max_iterations: Some(3),
            ..expect_sequence(&["edit_file"])
        },
    }
}

/// 任务 5：先按内容搜索定位，再改命中文件
pub fn search_then_edit_case() -> EvalCase {
    EvalCase {
        id: "fs-search-then-edit".to_string(),
        description: "搜索 TODO 命中 a.rs 后替换该标记".to_string(),
        prompt: "在 src 目录里找到含 TODO 的文件，把 TODO 标记改成 FIXED。".to_string(),
        fixture_files: vec![
            (
                "src/a.rs".to_string(),
                "// TODO: fix me\nfn a() {}\n".to_string(),
            ),
            ("src/b.rs".to_string(), "// done\nfn b() {}\n".to_string()),
        ],
        turns: vec![
            tool_turn(vec![tool_call(
                "call-search-todo",
                "search_files",
                json!({"content": "TODO", "path": "${WORKDIR}/src"}),
            )]),
            tool_turn(vec![tool_call(
                "call-edit-a",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/src/a.rs",
                    "old_str": "// TODO: fix me",
                    "new_str": "// FIXED"
                }),
            )]),
            text_turn("已完成：a.rs 中的 TODO 已替换为 FIXED，b.rs 未改动。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            files: vec![
                file_equals("src/a.rs", "// FIXED\nfn a() {}\n"),
                file_equals("src/b.rs", "// done\nfn b() {}\n"),
            ],
            max_iterations: Some(3),
            ..expect_sequence(&["search_files", "edit_file"])
        },
    }
}

/// 任务 6：递归列目录（只读，不产生文件改动）
pub fn list_directory_case() -> EvalCase {
    EvalCase {
        id: "fs-list-directory".to_string(),
        description: "递归列出 docs 目录结构".to_string(),
        prompt: "递归列出 docs 目录下的所有文件。".to_string(),
        fixture_files: vec![
            ("docs/readme.md".to_string(), "# readme\n".to_string()),
            ("docs/guide/intro.md".to_string(), "# intro\n".to_string()),
        ],
        turns: vec![
            tool_turn(vec![tool_call(
                "call-list-docs",
                "list_directory",
                json!({"path": "${WORKDIR}/docs", "recursive": true}),
            )]),
            text_turn("已完成：docs 下共有 readme.md 与 guide/intro.md 两个文件。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            max_iterations: Some(2),
            ..expect_sequence(&["list_directory"])
        },
    }
}

/// 任务 7：写入多级不存在的父目录（write_file 自动建目录）
pub fn create_nested_file_case() -> EvalCase {
    EvalCase {
        id: "fs-create-nested-file".to_string(),
        description: "写入 nested/deep/out.txt 并自动创建父目录".to_string(),
        prompt: "创建 nested/deep/out.txt，内容为 nested ok 加换行。".to_string(),
        fixture_files: vec![],
        turns: vec![
            tool_turn(vec![tool_call(
                "call-write-nested",
                "write_file",
                json!({
                    "file_path": "${WORKDIR}/nested/deep/out.txt",
                    "content": "nested ok\n"
                }),
            )]),
            text_turn("已完成：nested/deep/out.txt 已创建。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            files: vec![file_equals("nested/deep/out.txt", "nested ok\n")],
            max_iterations: Some(2),
            ..expect_sequence(&["write_file"])
        },
    }
}

/// 任务 8：编辑不存在文件失败 → 改用 write_file 恢复
pub fn edit_missing_then_write_case() -> EvalCase {
    EvalCase {
        id: "fs-edit-missing-then-write".to_string(),
        description: "edit_file 因文件不存在失败，随后用 write_file 创建".to_string(),
        prompt: "把 missing.txt 里的 a 改成 b；若文件不存在就创建它，内容为 created 加换行。"
            .to_string(),
        fixture_files: vec![],
        turns: vec![
            tool_turn(vec![tool_call(
                "call-edit-missing",
                "edit_file",
                json!({
                    "file_path": "${WORKDIR}/missing.txt",
                    "old_str": "a",
                    "new_str": "b"
                }),
            )]),
            tool_turn(vec![tool_call(
                "call-write-missing",
                "write_file",
                json!({
                    "file_path": "${WORKDIR}/missing.txt",
                    "content": "created\n"
                }),
            )]),
            text_turn("已完成：missing.txt 原本不存在，已创建为 created。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            tool_failures: 1,
            files: vec![file_equals("missing.txt", "created\n")],
            max_iterations: Some(3),
            ..expect_sequence(&["edit_file", "write_file"])
        },
    }
}

/// 任务 9：调用不存在的工具 → 失败被登记，本轮正常收尾（不 panic、不中断评估）
///
/// 当前 Agent 语义：整批工具调用全部无效时结束本轮运行（Done），
/// 因此该用例锁定的是「未知工具不崩溃、失败可观测」而非「自动改用其它工具」。
pub fn unknown_tool_rejected_case() -> EvalCase {
    EvalCase {
        id: "fs-unknown-tool-rejected".to_string(),
        description: "调用未知工具被拒绝，运行以 Done 收尾并记录工具失败".to_string(),
        prompt: "尝试用 magic_writer 把 ok 写入 ok.txt。".to_string(),
        fixture_files: vec![],
        turns: vec![
            tool_turn(vec![tool_call(
                "call-unknown-tool",
                "no_such_tool_xyz",
                json!({"target": "${WORKDIR}/ok.txt"}),
            )]),
            text_turn("已完成：magic_writer 不可用，本次未写入任何文件。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            tool_failures: 1,
            max_iterations: Some(2),
            ..expect_sequence(&["no_such_tool_xyz"])
        },
    }
}

/// 任务 10：纯文本回答（不调用任何工具）
pub fn no_tool_answer_case() -> EvalCase {
    EvalCase {
        id: "fs-no-tool-answer".to_string(),
        description: "无需工具时直接给出文本回答".to_string(),
        prompt: "用一句话解释一下幂等性是什么意思。".to_string(),
        fixture_files: vec![],
        turns: vec![text_turn(
            "幂等性是指同一操作重复多次与执行一次的效果相同。",
        )],
        harness: None,
        acceptance: None,
        expect: Expectations {
            files: vec![],
            max_iterations: Some(1),
            min_total_tokens: Some(150),
            ..expect_sequence(&[])
        },
    }
}

/// 任务 11：读取超长文件（触发分页提示，仍应成功）
pub fn read_large_file_case() -> EvalCase {
    let mut content = String::new();
    for i in 0..2_500 {
        content.push_str(&format!("line-{i}\n"));
    }
    EvalCase {
        id: "fs-read-large-file".to_string(),
        description: "读取 2500 行文件并确认分页可用".to_string(),
        prompt: "读取 big.log，确认文件开头是 line-0。".to_string(),
        fixture_files: vec![("big.log".to_string(), content)],
        turns: vec![
            tool_turn(vec![tool_call(
                "call-read-big",
                "read_file",
                json!({"file_path": "${WORKDIR}/big.log"}),
            )]),
            text_turn("已完成：big.log 首行为 line-0，超过一页时有续读提示。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            max_iterations: Some(2),
            ..expect_sequence(&["read_file"])
        },
    }
}

/// 任务 12：整体覆盖已存在文件
pub fn overwrite_existing_case() -> EvalCase {
    EvalCase {
        id: "fs-overwrite-existing".to_string(),
        description: "用 write_file 覆盖既有文件的全部内容".to_string(),
        prompt: "把 notes.txt 的内容整体替换为 replaced 加换行。".to_string(),
        fixture_files: vec![("notes.txt".to_string(), "old\n".to_string())],
        turns: vec![
            tool_turn(vec![tool_call(
                "call-overwrite",
                "write_file",
                json!({
                    "file_path": "${WORKDIR}/notes.txt",
                    "content": "replaced\n"
                }),
            )]),
            text_turn("已完成：notes.txt 已整体覆盖为 replaced。"),
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            files: vec![file_equals("notes.txt", "replaced\n")],
            max_iterations: Some(2),
            ..expect_sequence(&["write_file"])
        },
    }
}
