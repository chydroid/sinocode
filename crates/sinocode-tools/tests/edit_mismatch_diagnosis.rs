//! edit_file「0 处匹配」的诊断提示（v1.0.433）
//!
//! # 背景（2026-10-05 真实事故）
//!
//! 会话实证：上下文压缩后模型重建的 `old_str` 出现个别行失真——首行丢缩进
//! （`} finally {` 而非 `    } finally {`）与括号参数被改写
//! （`catch (e)` 而非 `catch (e, stackTrace)`）。旧版提示只有一句
//! 「未找到 old_str（0 处匹配）」，模型无从自查，同参数重试 6 次后
//! 被 Doom Loop 拦截，任务卡死。
//!
//! v1.0.433 给 0 匹配分支补上了「最接近位置 + 差异行」，本文件守门该诊断：
//! 必须在失败信息里点出真实行号、真实内容与差异行。
//!
//! v1.0.524 起增加「近失匹配」：差异仅限字符级（每行相似度 ≥0.90、总编辑距离
//! ≤5）且全文件唯一时自动按真实内容替换，并在结果里标注 `[近似匹配]`；
//! 结构性改写、并列候选、锚点缺失仍必须失败（见 TC-15.1/15.3/15.4/15.7）。

use std::sync::Arc;

use sinocode_tools::{ToolContext, ToolExecutor, ToolRegistry};

fn ctx_in(dir: &std::path::Path) -> ToolContext {
    ToolContext {
        working_dir: dir.to_string_lossy().to_string(),
        skip_approval: true,
        ..Default::default()
    }
}

/// 复刻事故现场：CRLF 的 Dart 片段，`catch` 带 `stackTrace`，模型抄成了 `catch (e)`。
const DART_CRLF: &str = "class _RegisterScreenState {\r\n  Future<void> _submit() async {\r\n    try {\r\n      await api.register();\r\n    } finally {\r\n      if (mounted) setState(() => _isLoading = false);\r\n    }\r\n  }\r\n    } catch (e, stackTrace) {\r\n      ScaffoldMessenger.of(context).showBanner(\r\n        SnackBanner(\r\n          content: Text('注册失败：$e'),\r\n        ),\r\n      );\r\n    }\r\n}\r\n";

/// 模型（压缩后）发出的失真 old_str：首行丢缩进 + 漏了 stackTrace
fn faulty_old() -> String {
    "} finally {\n      if (mounted) setState(() => _isLoading = false);\n    }\n  }\n    } catch (e) {\n      if (mounted) {\n        ScaffoldMessenger.of(context).showBanner(\n          SnackBanner(\n            content: Text('注册失败：$e'),\n".to_string()
}

async fn edit_err(tmp: &tempfile::TempDir, old_str: &str) -> String {
    let executor = ToolExecutor::new(Arc::new(ToolRegistry::default()), ctx_in(tmp.path()));
    match executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "register_screen.dart",
                "old_str": old_str,
                "new_str": "FIXED"
            }),
        )
        .await
    {
        Ok(r) => panic!("失真 old_str 不应被判成功: {:?}", r),
        Err(sinocode_tools::ToolError::ExecutionFailed { message, .. }) => message,
        Err(other) => panic!("预期 ExecutionFailed，实际: {:?}", other),
    }
}

/// TC-15.1: 首行丢缩进 + 括号参数被改写时，必须点出最接近位置与差异行
#[tokio::test]
async fn edit_mismatch_reports_nearest_and_diff() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("register_screen.dart"), DART_CRLF).unwrap();

    let msg = edit_err(&tmp, &faulty_old()).await;

    assert!(
        msg.contains("未找到 old_str"),
        "仍应如实报告 0 匹配: {}",
        msg
    );
    assert!(
        msg.contains("最接近位置"),
        "必须给出最接近位置（真实行号区间），实测: {}",
        msg
    );
    // 差异行必须点出真实文件里那行与模型抄的不一样
    assert!(
        msg.contains("catch (e, stackTrace)"),
        "必须点出参数被改写的真实内容，实测: {}",
        msg
    );
    assert!(
        msg.contains("不一致行"),
        "必须列出 old_str 与文件的差异行，实测: {}",
        msg
    );
    // 真实内容预览必须是「行号: 内容」形式，且把带 stackTrace 的那行露出来
    assert!(
        msg.contains(": ") && msg.contains("} catch (e, stackTrace) {"),
        "预览应带真实行号与真实内容，实测: {}",
        msg
    );
    // 结构性差异无法近似匹配时应给出可逐字复制的 old_str，避免模型照记忆重写
    assert!(
        msg.contains("可直接使用的 old_str"),
        "应提供可复制的精确 old_str，实测: {}",
        msg
    );
}

/// TC-15.2: 只错一个字符时走「近似匹配」修复，且结果里明确标注
#[tokio::test]
async fn edit_near_miss_single_char_diff() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("register_screen.dart"),
        "fn a() {\n    let x = 1;\n}\n",
    )
    .unwrap();

    let executor = ToolExecutor::new(Arc::new(ToolRegistry::default()), ctx_in(tmp.path()));
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "register_screen.dart",
                "old_str": "fn a() {\n    let x = 2;\n}\n",
                "new_str": "fn b() {\n    let x = 1;\n}\n"
            }),
        )
        .await
        .expect("单字符差异应被近似匹配修复");
    assert!(result.success);
    let content = result.content.unwrap_or_default();
    assert!(content.contains("[近似匹配]"), "实测: {}", content);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("register_screen.dart")).unwrap(),
        "fn b() {\n    let x = 1;\n}\n"
    );
}

/// TC-15.3: 完全无关的内容（trim 后也无一行相等）不崩，且仍如实失败
#[tokio::test]
async fn edit_mismatch_completely_unrelated() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("register_screen.dart"),
        "fn a() {\n    let x = 1;\n}\n",
    )
    .unwrap();

    let msg = edit_err(&tmp, "@@@ 完全无关的一段话 @@@\n第二行\n").await;

    assert!(msg.contains("未找到 old_str"), "实测: {}", msg);
    // 无锚点时不应编造「最接近位置」之外的误导信息，但也不得 panic
    assert!(!msg.contains("catch ("), "实测: {}", msg);
}

/// TC-15.4: 整片都不沾边时不得编造「最接近位置」，只如实报错、不崩
#[tokio::test]
async fn edit_mismatch_anchor_degradation() {
    let tmp = tempfile::tempdir().unwrap();
    let content: String = (1..=40)
        .map(|i| format!("line{} body {}\n", i, "x".repeat(i % 5)))
        .collect();
    std::fs::write(tmp.path().join("register_screen.dart"), &content).unwrap();

    let msg = edit_err(&tmp, "@@ 完全不相干的片段 @@\n@@ 第二行 @@\n").await;

    assert!(msg.contains("未找到 old_str"), "实测: {}", msg);
    assert!(
        !msg.contains("最接近位置"),
        "零命中时不应编造最接近位置，实测: {}",
        msg
    );
}

/// TC-15.5: 空 old_str / 超长 old_str 不得 panic
#[tokio::test]
async fn edit_mismatch_edge_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("register_screen.dart"), "hello\nworld\n").unwrap();

    // 空 old_str 走 InvalidArguments 分支（插入内容的既有契约），必须仍为失败
    let executor = ToolExecutor::new(Arc::new(ToolRegistry::default()), ctx_in(tmp.path()));
    let empty = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "register_screen.dart",
                "old_str": "",
                "new_str": "X"
            }),
        )
        .await;
    assert!(
        empty.is_err() || !empty.unwrap().success,
        "空 old_str 必须失败"
    );

    let huge = "zz\n".repeat(2000);
    let msg = edit_err(&tmp, &huge).await;
    assert!(msg.contains("未找到 old_str"), "实测: {}", msg);
}

/// TC-15.6: 复刻 2026-10-29 事故——Windows 路径反斜杠/点号抄错 + 制表符污染，
/// 曾连续 3 次「0 处匹配」卡死任务；现在应被唯一近似匹配修复。
#[tokio::test]
async fn edit_near_miss_windows_path_typo() {
    let tmp = tempfile::tempdir().unwrap();
    let content = "| 命令 | 用途 |\n\
                   |------|------|\n\
                   | `.\\scripts\\build.ps1` | 日常开发：版本同步 + `cargo build --release` | 视增量，10m~40m |\n\
                   | `.\\scripts\\build.ps1 -WithNsis` | 额外打 NSIS 安装包 | +13~16m |\n\
                   | `pwsh scripts\\publish.ps1 -Version X.Y.Z` | 发版全流程 | 约 1~3m |\n";
    std::fs::write(tmp.path().join("DEVELOPMENT.md"), content).unwrap();

    // 事故里的两种失真：丢前导点（`\scripts`）与 `\s` 被写成制表符
    let wrong_old = "| `.\\tscripts\\tbuild.ps1` | 日常开发：版本同步 + `cargo build --release` | 视增量，10m~40m |\n\
                     | `\\scripts\\build.ps1 -WithNsis` | 额外打 NSIS 安装包 | +13~16m |\n\
                     | `pwsh scripts\\publish.ps1 -Version X.Y.Z` | 发版全流程 | 约 1~3m |";
    let new_rows = "| `pwsh .sinocode\\cli_gnu_build.ps1` | 日常本地构建 CLI | 视增量 |\n\
                    | `pwsh .sinocode\\nsis_build.ps1` | 本地构建 GUI + NSIS 安装包 | +13~16m |\n\
                    | `pwsh scripts\\publish.ps1 -Version X.Y.Z` | 发版全流程 | 约 1~3m |";

    let executor = ToolExecutor::new(Arc::new(ToolRegistry::default()), ctx_in(tmp.path()));
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "DEVELOPMENT.md",
                "old_str": wrong_old,
                "new_str": new_rows
            }),
        )
        .await
        .expect("路径抄错一个点/反斜杠应被近似匹配修复");
    assert!(result.success);
    let out = result.content.unwrap_or_default();
    assert!(out.contains("[近似匹配]"), "实测: {}", out);
    let after = std::fs::read_to_string(tmp.path().join("DEVELOPMENT.md")).unwrap();
    assert!(
        !after.contains("build.ps1\\` | 日常开发"),
        "旧行应被替换: {}",
        after
    );
    assert!(after.contains("cli_gnu_build.ps1"), "新行应写入: {}", after);
}

/// TC-15.7: 两处几乎相同的候选块并列时不得猜——必须失败并给出诊断
#[tokio::test]
async fn edit_near_miss_ambiguous_windows_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let content = "| `a\\x.ps1` | 用途甲 | 1m |\n| `b\\y.ps1` | 用途乙 | 2m |\n\n\
                   | `a\\x.ps1` | 用途甲 | 1m |\n| `b\\y.ps1` | 用途乙 | 2m |\n";
    std::fs::write(tmp.path().join("dup.md"), content).unwrap();

    let executor = ToolExecutor::new(Arc::new(ToolRegistry::default()), ctx_in(tmp.path()));
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "dup.md",
                "old_str": "| `a\\x.ps1` | 用途甲 | 9m |\n| `b\\y.ps1` | 用途乙 | 2m |",
                "new_str": "REPLACED"
            }),
        )
        .await;
    match result {
        Ok(r) => panic!("并列候选不得静默替换: {:?}", r),
        Err(sinocode_tools::ToolError::ExecutionFailed { message, .. }) => {
            assert!(message.contains("未找到 old_str"), "实测: {}", message);
        }
        Err(other) => panic!("预期 ExecutionFailed，实际: {:?}", other),
    }
}
