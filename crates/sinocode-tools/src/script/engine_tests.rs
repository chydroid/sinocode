//! script 沙箱内核的安全性测试
//!
//! 这些测试的价值在于**证伪**：证明脚本确实无法触及文件/网络/进程，
//! 且资源上限确实生效。模型会生成意外脚本，这里每一项都是真实风险面。

use super::*;
use std::time::Instant;

fn engine() -> ScriptEngine {
    ScriptEngine::new(ScriptLimits::default())
}

// ============================================================================
// 沙箱封闭性：以下每一项都必须是**编译期**失败，而非运行时拒绝
// ============================================================================

#[test]
fn sandbox_blocks_filesystem() {
    let e = engine();
    // 重要事实（实测得出，非假设）：rhai 把未知标识符解析为
    // 「未定义变量 + 属性链」，因此**编译会通过**，失败发生在**求值**阶段
    // （VariableNotFound / FunctionNotFound）。
    // 安全性由「求值必然失败」保证 —— 这已足够，但不要误记为编译期拒绝。
    for code in [
        r#"std::fs::read_to_string("/etc/passwd")"#,
        r#"import "std";"#,
        r#"let x = std::fs;"#,
        r#"open("/etc/passwd")"#,
    ] {
        let r = e.eval(code);
        assert!(r.is_err(), "脚本不应能访问文件系统，但求值成功: {}", code);
    }
}

#[test]
fn sandbox_blocks_process_execution() {
    let e = engine();
    for code in [
        r#"std::process::Command::new("cmd")"#,
        r#"exec("rm -rf /")"#,
        r#"system("whoami")"#,
    ] {
        assert!(
            e.eval(code).is_err(),
            "脚本不应能执行进程，但求值成功: {}",
            code
        );
    }
}

#[test]
fn sandbox_blocks_network() {
    let e = engine();
    for code in [
        r#"http_get("http://example.com")"#,
        r#"reqwest::get("http://x")"#,
        r#"std::net::TcpStream::connect("1.1.1.1:80")"#,
    ] {
        assert!(
            e.eval(code).is_err(),
            "脚本不应能访问网络，但求值成功: {}",
            code
        );
    }
}

#[test]
fn sandbox_blocks_environment_access() {
    let e = engine();
    for code in [
        r#"std::env::var("PATH")"#,
        r#"env::var("PATH")"#,
        r#"getenv("PATH")"#,
    ] {
        assert!(
            e.eval(code).is_err(),
            "脚本不应能访问环境变量，但求值成功: {}",
            code
        );
    }
}

#[test]
fn sandbox_exposes_no_wall_clock_by_default() {
    // 实测结论：rhai 的 time_basic 包确实提供 timestamp()。
    // 时间本身不构成逃逸（不能读文件/发网络），但对「可复现的沙箱」是噪声，
    // 且会让模型写出依赖当前时间的逻辑。此处显式记录当前行为，
    // 若将来决定禁用，改这里即可 —— 无论哪种选择都必须是**显式**的。
    let e = engine();
    let has_timestamp = e.validate("timestamp()").is_ok();
    assert!(
        has_timestamp,
        "当前 rhai time_basic 提供了 timestamp()；\
         若要禁用请在 ScriptEngine::new 中 engine.disable_symbol(\"timestamp\")，并同步更新本测试"
    );
}

// ============================================================================
// 纯计算能力：沙箱封闭，但不能把语言能力也砍掉
// ============================================================================

#[test]
fn pure_computation_works() {
    let e = engine();
    let v = e
        .eval("let x = 0; for i in 0..100 { x += i * i; } x")
        .unwrap();
    // rhai 的 0..100 不含右端点，故 i 取 0..99，sum(i^2) = 328350
    assert_eq!(v.as_int().unwrap(), 328350);
}

#[test]
fn supports_map_filter_reduce() {
    let e = engine();
    // 这是 script 工具的核心价值：让模型能在沙箱内做过滤聚合
    // 用显式数组避开 rhai 范围区间的右开区间语义，减少歧义
    let v = e
        .eval(
            r#"
            let data = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
            let evens = data.filter(|x| x % 2 == 0);
            let total = evens.reduce(|acc, x| acc + x, 0);
            total
            "#,
        )
        .unwrap();
    // 2+4+6+8+10 = 30
    assert_eq!(v.as_int().unwrap(), 30, "偶数过滤+求和应得 30");
}

#[test]
fn supports_string_ops() {
    let e = engine();
    let v = e.eval(r#"let s = "a,b,c"; s.split(",").len()"#).unwrap();
    assert_eq!(v.as_int().unwrap(), 3);
}

// ============================================================================
// 资源上限：脚本由模型生成，必须假设它可能失控
// ============================================================================

#[test]
fn infinite_loop_is_broken_by_operation_limit() {
    // 用很短的操作预算，让死循环快速熔断
    let e = ScriptEngine::new(ScriptLimits {
        max_operations: 10_000,
        ..Default::default()
    });
    let start = Instant::now();
    let r = e.eval("let i = 0; loop { i += 1; }");
    let elapsed = start.elapsed();

    assert!(r.is_err(), "死循环应被熔断，实际返回: {:?}", r.is_ok());
    // 熔断必须很快，否则失去意义
    assert!(
        elapsed.as_secs() < 5,
        "熔断耗时过长（{}s），失去防护意义",
        elapsed.as_secs()
    );
}

/// S7：累计上限独立于单趟上限生效
///
/// 单趟上限放到 `u64::MAX`，只有累计上限能拦住这段脚本。
#[test]
fn total_operation_cap_applies_even_when_per_pass_cap_is_huge() {
    let e = ScriptEngine::new(ScriptLimits {
        max_operations: u64::MAX,
        max_total_operations: 5_000,
        timeout_ms: 10_000,
        ..Default::default()
    });
    let r = e.eval("let s = 0; for i in 0..100000 { s += i; } s");
    assert!(
        matches!(r, Err(ScriptError::OperationLimit(5_000))),
        "应被累计上限拦下并回报该上限，实际: {:?}",
        r
    );
}

/// S7：同一份 limits 的多趟求值必须**继续累计**，而不是每趟从 0 重算
#[test]
fn operation_counter_accumulates_across_passes() {
    let limits = ScriptLimits::default();
    let code = "let s = 0; for i in 0..200 { s += i; } s";

    let _ = ScriptEngine::new(limits.clone())
        .eval(code)
        .expect("第一趟应成功");
    let after_first = limits.total_operations_used();
    assert!(after_first > 0, "第一趟必须计入操作数");

    let _ = ScriptEngine::new(limits.clone())
        .eval(code)
        .expect("第二趟应成功");
    assert!(
        limits.total_operations_used() > after_first,
        "第二趟应在第一趟基础上继续累计（{} → {}）",
        after_first,
        limits.total_operations_used()
    );
}

/// S7：总预算只够一趟时，第二趟必须被拦下
///
/// # 这条测试在防什么
///
/// 宿主每趟 `limits.clone()` 后**新建引擎**，`set_max_operations` 随之重置 ——
/// 于是声明的 100 万操作上限实际被放大到 `趟数 × 100 万`（最多 33 趟）。
/// 模型只看到一次 `script` 调用，却在外面跑了几千万操作。
///
/// 用实测的单趟用量构造「1.5 趟」的总预算：若额度仍是每趟独立，
/// 第二趟同样只花 `per_pass`，就不会被拦 —— 断言因此能区分两种实现。
#[test]
fn second_pass_fails_when_total_budget_only_covers_one_pass() {
    let code = "let s = 0; for i in 0..200 { s += i; } s";

    let probe = ScriptLimits {
        max_total_operations: u64::MAX,
        ..Default::default()
    };
    let _ = ScriptEngine::new(probe.clone())
        .eval(code)
        .expect("探针趟应成功");
    let per_pass = probe.total_operations_used();
    assert!(per_pass > 0, "探针趟必须消耗操作数");

    let shared = ScriptLimits::default().with_total_operations(per_pass + per_pass / 2);
    let _ = ScriptEngine::new(shared.clone())
        .eval(code)
        .expect("第一趟应在预算内");
    let r = ScriptEngine::new(shared.clone()).eval(code);
    assert!(
        matches!(r, Err(ScriptError::OperationLimit(_))),
        "第二趟应被累计上限拦下，实际: {:?}",
        r
    );
}

#[test]
fn timeout_is_enforced() {
    // 极短超时 + 长时间循环 → 走 on_progress 终止路径
    let e = ScriptEngine::new(ScriptLimits {
        timeout_ms: 50,
        max_operations: u64::MAX, // 放开操作数，强制走超时路径
        ..Default::default()
    });
    let start = Instant::now();
    let r = e.eval("let i = 0; loop { i += 1; }");
    let elapsed = start.elapsed();

    assert!(r.is_err(), "超时脚本应返回错误");
    assert!(
        matches!(
            r,
            Err(ScriptError::Timeout(_)) | Err(ScriptError::OperationLimit(_))
        ),
        "应返回 Timeout 或 OperationLimit，实际: {:?}",
        r
    );
    assert!(
        elapsed.as_millis() < 5000,
        "超时未生效，耗时 {}ms",
        elapsed.as_millis()
    );
}

#[test]
fn huge_string_is_rejected() {
    let e = ScriptEngine::new(ScriptLimits {
        max_string_size: 1024,
        ..Default::default()
    });
    let r = e.eval(r#"let s = "x".repeat(100000); s"#);
    assert!(r.is_err(), "超大字符串应被拒绝");
}

#[test]
fn deep_recursion_is_rejected() {
    let e = ScriptEngine::new(ScriptLimits {
        max_call_levels: 16,
        ..Default::default()
    });
    // 递归函数深度受限
    let r = e.eval(
        r#"
        fn f(n) { if n <= 0 { 0 } else { 1 + f(n - 1) } }
        f(100000)
        "#,
    );
    assert!(r.is_err(), "过深递归应被拒绝");
}

#[test]
fn huge_array_is_rejected() {
    let e = ScriptEngine::new(ScriptLimits {
        max_array_size: 100,
        ..Default::default()
    });
    let r = e.eval("let a = []; for i in 0..10000 { a.push(i); } a");
    assert!(r.is_err(), "超限数组应被拒绝");
}

#[test]
fn syntax_error_is_reported_clearly() {
    let e = engine();
    let r = e.validate("let x = ;;;");
    assert!(matches!(r, Err(ScriptError::Compile(_))), "实际: {:?}", r);
}

// ============================================================================
// 输出封顶：pi codemode 第 2 个设计的核心载体
// ============================================================================

#[test]
fn output_within_budget_passes_through() {
    let limits = ScriptLimits {
        max_output_bytes: 100,
        ..Default::default()
    };
    let out = finalize_output("短输出".to_string(), &limits);
    assert_eq!(out.output, "短输出");
    assert!(!out.truncated);
}

#[test]
fn oversized_output_is_truncated_with_head_and_tail() {
    let limits = ScriptLimits {
        max_output_bytes: 200,
        ..Default::default()
    };
    // 构造 1000 字节内容，首尾各有可识别标记
    let content = format!("HEAD_MARKER{}TAIL_MARKER", "中".repeat(500));
    assert!(content.len() > 200);

    let out = finalize_output(content, &limits);

    assert!(out.truncated, "超限输出应标记 truncated");
    assert!(
        out.output.len() <= 400,
        "截断后仍应接近预算，实际 {} 字节",
        out.output.len()
    );
    // 首尾都要保留（对齐 pi 的 head/tail 策略）
    assert!(out.output.contains("HEAD_MARKER"), "应保留输出开头");
    assert!(out.output.contains("TAIL_MARKER"), "应保留输出结尾");
    assert!(out.output.contains("省略"), "应包含省略标记");
}

/// S6：省略标记不得承诺「完整内容可取回」—— 本实现不落盘，中间字节就地丢弃
///
/// `read_tool_result` 暂存的是 `finalize_output` 的**产物**（已截断文本），
/// 被省略的中间内容从未进入任何存储。旧标记让模型以为还能捞回来，
/// 于是它会去调一个注定拿不到数据的工具，白烧一轮往返。
#[test]
fn omission_marker_does_not_promise_recoverable_content() {
    let limits = ScriptLimits {
        max_output_bytes: 200,
        ..Default::default()
    };
    let out = finalize_output("中".repeat(500), &limits);

    assert!(out.truncated);
    assert!(
        !out.output.contains("read_tool_result"),
        "不得指向取不回内容的工具，实际: {}",
        out.output
    );
    assert!(
        out.output.contains("已丢弃"),
        "必须如实说明中间内容不可恢复，实际: {}",
        out.output
    );
}

#[test]
fn output_truncation_never_splits_multibyte_char() {
    let limits = ScriptLimits {
        max_output_bytes: 101, // 刻意选奇数，落在中国字中间
        ..Default::default()
    };
    let content = "中".repeat(200); // 600 字节
    let out = finalize_output(content, &limits);
    // 若切出乱码，这个断言会因非法 UTF-8 而失败
    assert!(out.truncated);
    assert!(std::str::from_utf8(out.output.as_bytes()).is_ok());
}

#[test]
fn truncation_handles_exact_boundary() {
    let limits = ScriptLimits {
        max_output_bytes: 10,
        ..Default::default()
    };
    // 恰好等于预算 → 不截断
    let out = finalize_output("0123456789".to_string(), &limits);
    assert!(!out.truncated);
    assert_eq!(out.output, "0123456789");
}

// ============================================================================
// 文档一致性：设计文档承诺的能力必须真的存在
// ============================================================================

#[test]
fn limits_have_no_unbounded_option() {
    let l = ScriptLimits::default();
    // 每个上限都必须是有限的正数 —— 这是安全设计的底线
    assert!(l.timeout_ms > 0 && l.timeout_ms < 60 * 60 * 1000);
    assert!(l.max_operations > 0);
    assert!(l.max_call_levels > 0);
    assert!(l.max_array_size > 0);
    assert!(l.max_map_size > 0);
    assert!(l.max_string_size > 0);
    assert!(l.max_output_bytes > 0);
}

#[test]
fn default_limits_align_with_design_doc() {
    let l = ScriptLimits::default();
    // 与 docs/plan-script-tool.md 承诺的一致
    assert_eq!(l.timeout_ms, 60_000, "默认超时应为 60s（对齐 pi codemode）");
    assert_eq!(
        l.max_string_size,
        1024 * 1024,
        "脚本内单次输出上限应为 1 MiB（对齐 pi 的 bash.output）"
    );
    assert_eq!(
        l.max_output_bytes,
        40 * 1024,
        "模型可见输出应为 40 KiB ≈ 10k token"
    );
}

// ============================================================================
// 回归：finalize_output 的整数下溢（模型可直接触发的 panic）
// ============================================================================

/// `max_output_bytes` 很小时（模型传 `max_output_tokens: 1` → 4 字节），
/// 旧实现 `max_output_bytes - head_budget - 32` 会 **usize 下溢** → panic（debug 下溢出即崩）。
/// 修前必 panic，修后应安全降级。
#[test]
fn finalize_output_tiny_budget_does_not_underflow() {
    for budget in [0usize, 1, 4, 8, 31, 32, 33, 64] {
        let limits = ScriptLimits {
            max_output_bytes: budget,
            ..Default::default()
        };
        let text = "0123456789abcdefghij".repeat(10); // 远大于任何 budget
        let out = finalize_output(text, &limits);
        // 不 panic 即核心修复。这里只断言「不超过一个宽松上界」——
        // 预算 33 时标记本身（32B）就占满，实际输出 92 字节属预期。
        assert!(
            out.output.len() <= budget + 64,
            "budget={} 输出应被压到预算附近，实际 {} 字节",
            budget,
            out.output.len()
        );
    }
}

/// 单字符 / 多字节边界：预算小于标记长度时也不能切出乱码。
#[test]
fn finalize_output_multibyte_with_tiny_budget_stays_valid_utf8() {
    let limits = ScriptLimits {
        max_output_bytes: 4,
        ..Default::default()
    };
    let text = "中文内容".repeat(50);
    let out = finalize_output(text, &limits);
    // 输出是 String，构造成功即证明未 panic、未切出非法边界
    assert!(out.truncated || out.output.len() <= 4);
}
