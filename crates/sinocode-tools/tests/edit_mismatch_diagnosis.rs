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
//! 必须在失败信息里点出真实行号、真实内容与差异行，且失败就是失败（不静默替换）。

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
}

/// TC-15.2: 只错一行时同样应指出该行，且不误报为成功
#[tokio::test]
async fn edit_mismatch_single_line_diff() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("register_screen.dart"),
        "fn a() {\n    let x = 1;\n}\n",
    )
    .unwrap();

    let msg = edit_err(&tmp, "fn a() {\n    let x = 2;\n}\n").await;

    assert!(msg.contains("最接近位置"), "实测: {}", msg);
    assert!(msg.contains("不一致行"), "实测: {}", msg);
    assert!(
        msg.contains("let x = 1;"),
        "应展示文件真实行，实测: {}",
        msg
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
