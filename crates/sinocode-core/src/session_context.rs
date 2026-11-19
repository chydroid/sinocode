// =============================================================================
// SinoCode Core - Session Context 信封（host 生成的运行态快照）
// =============================================================================
// 对齐 Reasonix `internal/sessioncontext/session_context.go`。
//
// 核心思想：把「运行态事实」（环境 / 工作区 / 背景记忆 / Skills 目录）封装成
// 一条由 host 生成的 `<session-context>` 消息，插在用户轮到来的正前方。它是
// 独立于 system 提示的「缓存对齐信封」：
//
//   1. system 提示词本身零变动 → 稳定的系统前缀始终可命中 provider 前缀缓存；
//   2. 仅当信封内容（记忆 / Skills 变更等）变化时，才重排该信封块的 KV；
//   3. Sections 按「更稳定在后则越靠前」的顺序渲染（stable 优先），使后续
//      Section 变化时前面的稳定段仍能复用前缀缓存；
//   4. 信封带 SHA-256 digest，可直接用于比对与前缀 shape 诊断。
//
// 权威语义：`PolicyBlock` 注入系统提示，声明信封是「最新后台事实」，可覆盖
// 早前信封，但绝不覆盖 system 提示、长期指令或用户当前请求。
// =============================================================================

use sha2::{Digest, Sha256};

const VERSION: i64 = 1;

const OPEN_TAG: &str = r#"<session-context version="1">"#;
const CLOSE_TAG: &str = "</session-context>";
const PREAMBLE: &str =
    "This host-generated snapshot supersedes every earlier session-context snapshot.";
const DIGEST_PREFIX: &str = "Digest: sha256:";

/// session-context 的各个 Section，按声明顺序渲染。
///
/// 把「更稳定的运行态段」放在前面，这样当后面的 Skills 目录或背景记忆变化时，
/// 自动前缀缓存仍能复用处在前面的稳定段（对齐 Reasonix Sections 注释）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sections {
    pub environment: String,
    pub workspace: String,
    pub background_memory: String,
    pub skills_catalog: String,
}

impl Sections {
    pub fn is_empty(&self) -> bool {
        self.environment.trim().is_empty()
            && self.workspace.trim().is_empty()
            && self.background_memory.trim().is_empty()
            && self.skills_catalog.trim().is_empty()
    }
}

/// 一个完整的、已验证的 v1 信封。`content` 是 provider 可见的精确表示，
/// `digest` 只覆盖归一化后的正文（不含外层标签）.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub version: i64,
    pub digest: String,
    pub content: String,
    pub sections: Sections,
}

/// 提供 URL 安全、无正文泄露的诊断指纹。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SectionStat {
    pub digest: String,
    pub chars: usize,
}

/// 仅含哈希与长度的诊断指纹，安全用于遥测（绝不暴露记忆原文 / Skills 描述 / 路径）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diagnostics {
    pub environment: SectionStat,
    pub workspace: SectionStat,
    pub background_memory: SectionStat,
    pub skills_catalog: SectionStat,
}

/// 注入系统提示的缓存稳定指令，定义 host 生成快照的权威与替换语义。
pub fn policy_block() -> String {
    "# Session context\n\n".to_string()
        + "A host-generated `<session-context>` message may appear right before a user turn. "
        + "Treat the latest snapshot as current runtime background: it supersedes earlier snapshots, "
        + "but never overrides this system prompt, standing instructions, or the user's current request."
}

/// 渲染一个确定性的 v1 信封。全部为空时返回全零 Snapshot（调用方可保持既有字节）。
pub fn build(sections: Sections) -> Snapshot {
    let sections = normalize_sections(sections);
    if sections.is_empty() {
        return Snapshot {
            version: VERSION,
            digest: String::new(),
            content: String::new(),
            sections,
        };
    }

    let mut body = String::new();
    body.push_str(PREAMBLE);
    body.push_str("\n\n");
    body.push_str(&section_manifest(&sections));
    append_section(&mut body, "Environment", &sections.environment);
    append_section(&mut body, "Workspace", &sections.workspace);
    append_section(&mut body, "Background memory", &sections.background_memory);
    append_section(&mut body, "Skills catalog", &sections.skills_catalog);

    let digest = digest_of(&body);
    let content = format!(
        "{}\n{}\n\n{}{}\n{}",
        OPEN_TAG, body, DIGEST_PREFIX, digest, CLOSE_TAG
    );
    Snapshot {
        version: VERSION,
        digest,
        content,
        sections,
    }
}

/// 校验一个完整的 v1 信封。返回 `Ok(Snapshot)` 表示有效，否则为 `Err`。
/// 解析失败返回 None 语义 —— 上层据此把非法块当普通文本处理（见 `split_blocks`）。
pub fn parse(content: &str) -> Option<Snapshot> {
    let content = content.trim();
    if !content.starts_with(&format!("{}\n", OPEN_TAG))
        || !content.ends_with(&format!("\n{}", CLOSE_TAG))
    {
        return None;
    }
    let inner = content
        .trim_start_matches(&format!("{}\n", OPEN_TAG))
        .trim_end_matches(&format!("\n{}", CLOSE_TAG));
    let marker = format!("\n\n{}", DIGEST_PREFIX);
    let digest_pos = inner.rfind(&marker)?;
    let body = &inner[..digest_pos];
    let digest = &inner[digest_pos + marker.len()..];

    if digest.len() != 64
        || digest.to_lowercase() != digest
        || digest_of(body) != digest
        || !body.starts_with(PREAMBLE)
    {
        return None;
    }
    let sections = parse_sections(body)?;
    Some(Snapshot {
        version: VERSION,
        digest: digest.to_string(),
        content: content.to_string(),
        sections,
    })
}

/// 独立对每个归一化 Section 打指纹，仅用于遥测诊断。
pub fn section_diagnostics(snapshot: &Snapshot) -> Diagnostics {
    Diagnostics {
        environment: section_stat(&snapshot.sections.environment),
        workspace: section_stat(&snapshot.sections.workspace),
        background_memory: section_stat(&snapshot.sections.background_memory),
        skills_catalog: section_stat(&snapshot.sections.skills_catalog),
    }
}

/// 按原始内容精确拆分，把每个完整的 v1 信封与其它文本分隔开。
///
/// 用于 provider 转换：严格 role 的 provider 可能在序列化前合并相邻 user 消息，
/// 通过 `split_blocks` 还原缓存断点边界而不改变模型看到的文本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub text: String,
    pub is_session_context: bool,
}

pub fn split_blocks(content: &str) -> Vec<Part> {
    if content.is_empty() {
        return Vec::new();
    }
    let mut parts: Vec<Part> = Vec::new();
    let mut remaining = content;
    loop {
        let start = remaining.find(OPEN_TAG);
        let Some(start_pos) = start else {
            push_text_part(&mut parts, remaining);
            break;
        };
        let mut search = start_pos + OPEN_TAG.len();
        let mut first_end: Option<usize> = None;
        let mut valid_end: Option<usize> = None;
        while search < remaining.len() {
            let Some(end_rel) = remaining[search..].find(CLOSE_TAG) else {
                break;
            };
            let end = search + end_rel + CLOSE_TAG.len();
            if first_end.is_none() {
                first_end = Some(end);
            }
            if parse(&remaining[start_pos..end]).is_some() {
                valid_end = Some(end);
                break;
            }
            search = end;
        }
        match valid_end {
            Some(end) => {
                push_text_part(&mut parts, &remaining[..start_pos]);
                parts.push(Part {
                    text: remaining[start_pos..end].to_string(),
                    is_session_context: true,
                });
                remaining = &remaining[end..];
            }
            None => {
                let cut = match first_end {
                    Some(e) => e,
                    None => start_pos + OPEN_TAG.len(),
                };
                push_text_part(&mut parts, &remaining[..cut]);
                remaining = &remaining[cut..];
            }
        }
    }
    parts
}

/// 某段文本是否恰好是一个有效信封。
pub fn is_content(content: &str) -> bool {
    parse(content).is_some()
}

// ============================== 内部辅助 ====================================

fn append_section(body: &mut String, heading: &str, value: &str) {
    if value.trim().is_empty() {
        return;
    }
    body.push_str(&format!("\n\n## {}\n\n{}", heading, value));
}

fn section_manifest(sections: &Sections) -> String {
    format!(
        "Section lengths: Environment={}; Workspace={}; Background memory={}; Skills catalog={}",
        sections.environment.len(),
        sections.workspace.len(),
        sections.background_memory.len(),
        sections.skills_catalog.len()
    )
}

fn normalize_sections(sections: Sections) -> Sections {
    Sections {
        environment: normalize_section(sections.environment, "Environment"),
        workspace: normalize_section(sections.workspace, "Workspace"),
        background_memory: normalize_section(sections.background_memory, "Background memory"),
        skills_catalog: normalize_section(sections.skills_catalog, "Skills catalog"),
    }
}

/// 归一化单个 Section：trim + 去 CRLF + 去掉可能误带的自身 heading。
fn normalize_section(value: String, heading: &str) -> String {
    let value = value.trim().replace("\r\n", "\n").replace('\r', "\n");
    let prefix = format!("## {}", heading);
    if value == prefix {
        return String::new();
    }
    if let Some(rest) = value.strip_prefix(&format!("{}\n", prefix)) {
        rest.trim().to_string()
    } else {
        value.to_string()
    }
}

/// Section 规格：标题 + 赋值函数
type SectionSpec = (&'static str, fn(&mut Sections, String));

/// 从正文解析各 Section。要求以 PREAMBLE + manifest 开头的 framing 形态，
/// 并通过 manifest 长度逐段截取，避免歧义。
fn parse_sections(body: &str) -> Option<Sections> {
    let framed_prefix = format!("{}\n\nSection lengths: ", PREAMBLE);
    let rest = body.strip_prefix(&framed_prefix)?;
    let (manifest_line, payload) = rest.split_once("\n\n")?;
    let lengths = parse_manifest(manifest_line)?;

    let specs: [SectionSpec; 4] = [
        ("## Environment\n\n", |s: &mut Sections, v| {
            s.environment = v
        }),
        ("## Workspace\n\n", |s: &mut Sections, v| s.workspace = v),
        ("## Background memory\n\n", |s: &mut Sections, v| {
            s.background_memory = v
        }),
        ("## Skills catalog\n\n", |s: &mut Sections, v| {
            s.skills_catalog = v
        }),
    ];

    let mut sections = Sections::default();
    let mut payload = payload;
    for (i, (heading, set)) in specs.iter().enumerate() {
        let n = lengths[i];
        if n == 0 {
            continue;
        }
        if !payload.starts_with(heading) {
            return None;
        }
        payload = &payload[heading.len()..];
        if payload.len() < n {
            return None;
        }
        // manifest 里的长度来自消息正文本身（模型或用户可写）。长度在字节上合法
        // 不代表落在字符边界上：把 `n` 指向多字节 UTF-8 字符中间会让 `&payload[..n]`
        // panic。此函数在 `step_prompt` 的 retain 里逐条消息调用，必须只返回 None。
        if !payload.is_char_boundary(n) {
            return None;
        }
        let value = &payload[..n];
        if value.trim() != value {
            return None;
        }
        set(&mut sections, value.to_string());
        payload = &payload[n..];
        // 跳过下一个有内容的 Section 前的分隔
        for &len in &lengths[(i + 1)..4] {
            if len > 0 {
                if !payload.starts_with("\n\n") {
                    return None;
                }
                payload = &payload[2..];
                break;
            }
        }
    }
    if !payload.trim().is_empty() {
        return None;
    }
    Some(sections)
}

#[allow(clippy::needless_range_loop)]
fn parse_manifest(line: &str) -> Option<[usize; 4]> {
    let names = [
        "Environment",
        "Workspace",
        "Background memory",
        "Skills catalog",
    ];
    let parts: Vec<&str> = line.split("; ").collect();
    if parts.len() != 4 {
        return None;
    }
    let mut lengths = [0usize; 4];
    for i in 0..4 {
        let (name, raw) = parts[i].split_once('=')?;
        if name != names[i] {
            return None;
        }
        lengths[i] = raw.parse::<usize>().ok()?;
    }
    Some(lengths)
}

fn section_stat(value: &str) -> SectionStat {
    if value.trim().is_empty() {
        return SectionStat::default();
    }
    SectionStat {
        digest: digest_of(value),
        chars: value.chars().count(),
    }
}

fn digest_of(body: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(body.as_bytes());
    let out = hasher.finalize();
    let mut s = String::with_capacity(64);
    for byte in out {
        s.push_str(&format!("{:02x}", byte));
    }
    s
}

fn push_text_part(parts: &mut Vec<Part>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = parts.last_mut() {
        if !last.is_session_context {
            last.text.push_str(text);
            return;
        }
    }
    parts.push(Part {
        text: text.to_string(),
        is_session_context: false,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Sections {
        Sections {
            environment: "OS: Windows\nShell: PowerShell".to_string(),
            workspace: "E:/dev/proj".to_string(),
            background_memory: "built v1.0.233 yesterday".to_string(),
            skills_catalog: "skill-a: desc\nskill-b: desc".to_string(),
        }
    }

    #[test]
    fn build_parse_roundtrip() {
        let snap = build(sample());
        assert!(!snap.digest.is_empty());
        assert!(snap.digest.len() == 64);
        let parsed = parse(&snap.content).expect("should parse own build");
        assert_eq!(parsed, snap);
        assert_eq!(parsed.sections, sample());
    }

    #[test]
    fn build_empty_returns_zero() {
        let snap = build(Sections::default());
        assert!(snap.content.is_empty());
        assert!(snap.digest.is_empty());
    }

    #[test]
    fn digest_changes_when_memory_changes() {
        let mut a = sample();
        let d1 = build(a.clone()).digest;
        a.background_memory = "changed".to_string();
        let d2 = build(a).digest;
        assert_ne!(d1, d2);
    }

    #[test]
    fn sections_stable_first_does_not_change_bytes_for_same_input() {
        let d1 = build(sample()).content;
        let d2 = build(sample()).content;
        assert_eq!(d1, d2, "相同输入必须字节稳定");
    }

    #[test]
    fn parse_rejects_tampered_inner() {
        let snap = build(sample());
        let tampered = snap.content.replace("built v1.0.233", "tampered!");
        assert!(parse(&tampered).is_none());
    }

    #[test]
    fn split_blocks_finds_envelope_and_keeps_text() {
        let env = build(sample());
        let combined = format!("prefix {}\n{}", env.content, "\nsuffix");
        let parts = split_blocks(&combined);
        assert!(parts.iter().any(|p| p.is_session_context));
        let plain = parts
            .iter()
            .filter(|p| !p.is_session_context)
            .map(|p| p.text.clone())
            .collect::<String>();
        assert!(plain.contains("prefix"));
        assert!(plain.contains("suffix"));
    }

    #[test]
    fn parse_rejects_section_length_inside_multibyte_char() {
        // 构造一条「清单长度指向多字节字符中间」的信封：字节长度合法（1 <= 2），
        // 但不在 UTF-8 字符边界上。修复前 `&payload[..n]` 直接 panic。
        let body = format!(
            "{}\n\nSection lengths: Environment=1; Workspace=0; Background memory=0; Skills catalog=0\n\n## Environment\n\né",
            PREAMBLE
        );
        let content = format!(
            "{}\n{}\n\n{}{}\n{}",
            OPEN_TAG,
            body,
            DIGEST_PREFIX,
            digest_of(&body),
            CLOSE_TAG
        );
        assert!(
            parse(&content).is_none(),
            "非字符边界的清单长度必须被拒绝而不是 panic"
        );
        assert!(!is_content(&content));
    }

    #[test]
    fn is_content_validates() {
        let snap = build(sample());
        assert!(is_content(&snap.content));
        assert!(!is_content("not an envelope"));
    }

    #[test]
    fn policy_block_mentions_authority() {
        let p = policy_block();
        assert!(p.contains("<session-context>"));
        assert!(p.contains("supersedes"));
    }
}
