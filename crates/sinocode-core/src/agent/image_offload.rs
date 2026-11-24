// =============================================================================
// SinoCode Core - 图片卸载投影（image offload）
// =============================================================================
//
// 背景（对照 DSH 的 `compaction-image-offload`）：
// 图片以 base64 内联进请求，一张 1MB 的 PNG 约占 1.33M 字符。长会话里
// 早期图片对当前任务几乎没有价值，却每轮都重复计入输入 token，甚至直接
// 把上下文撑到压缩阈值。
//
// 本模块只在**请求构建时**做投影：
// - `messages` 永远保留原始图片（rewind / 导出 / UI 不受影响）；
// - 从最新消息往前保留，直到张数或字节预算先用完；
// - 超出的图片整条消息一起替换为文本占位符，避免一条消息里一半图一半文字
//   造成的语义断裂。
//
// 不做的事：
// - 不落盘、不压缩图片、不改变 `read_file` 的图片读取行为；
// - 不处理 assistant 消息里的图片（当前协议只在 user 多模态消息放图）。
// =============================================================================

use sinocode_models::types::{ChatMessage, ContentBlock, ImageSource, MessageContent};
use sinocode_tools::attachment_store::AttachmentStore;

/// 单张图片在请求里的近似字节数（base64 字符串长度；URL 记 0）
fn image_wire_bytes(source: &ImageSource) -> usize {
    match source {
        ImageSource::Base64 { data, .. } => data.len(),
        ImageSource::Url { .. } => 0,
    }
}

/// 图片的展示描述（媒体类型 / URL）
fn describe(source: &ImageSource) -> String {
    match source {
        ImageSource::Base64 { media_type, .. } => media_type.clone(),
        ImageSource::Url { url } => {
            let short: String = url.chars().take(80).collect();
            format!("url={short}")
        }
    }
}

/// 卸载后的占位文本
///
/// 刻意说明「原图仍在历史里」，并给出 `read_attachment` 的 id，避免模型以为
/// 图片内容真的丢失而重复读取；id 指向内容寻址仓库，压缩/导出后仍可取回。
fn placeholder(source: &ImageSource, store: &AttachmentStore) -> String {
    let kib = image_wire_bytes(source) / 1024;
    match source {
        ImageSource::Base64 { media_type, data } => {
            let store_hint = match store.store_image(media_type, data) {
                Ok(id) => format!(
                    "原始图片已存入附件仓库：调用 read_attachment(attachment_id=\"{id}\") 可重新查看。"
                ),
                Err(e) => {
                    tracing::warn!("图片卸载时写入附件仓库失败（占位符将不含 id）: {e}");
                    "原始图片仍在会话历史中；需要时用 read_file 重新读取原文件。".to_string()
                }
            };
            format!(
                "[图片已移出上下文以控制请求体积（{}，约 {} KB）。{store_hint}]",
                describe(source),
                kib
            )
        }
        ImageSource::Url { .. } => format!(
            "[图片已移出上下文以控制请求体积（{}，约 {} KB）。原始图片仍保留在会话历史中。]",
            describe(source),
            kib
        ),
    }
}

/// 请求构建期的图片卸载投影
///
/// - `max_images`：最多保留的图片张数；`0` 表示全部卸载
/// - `max_bytes`：最多保留的 base64 总字节；`0` 表示不按字节保留（张数为准）
///
/// 返回新消息列表；输入被消费，但语义上是不可变投影（调用方传的是克隆）。
pub(crate) fn project_image_offload(
    messages: Vec<ChatMessage>,
    max_images: usize,
    max_bytes: usize,
    store: &AttachmentStore,
) -> Vec<ChatMessage> {
    let mut out = messages;
    let mut kept_images = 0usize;
    let mut kept_bytes = 0usize;
    let mut offloaded = 0usize;

    // 从最新到最旧：保留最近的图片
    for message in out.iter_mut().rev() {
        let MessageContent::Blocks(blocks) = &mut message.content else {
            continue;
        };

        let mut message_images = 0usize;
        let mut message_bytes = 0usize;
        for block in blocks.iter() {
            if let ContentBlock::Image { source } = block {
                message_images += 1;
                message_bytes = message_bytes.saturating_add(image_wire_bytes(source));
            }
        }
        if message_images == 0 {
            continue;
        }

        let fits_count = kept_images.saturating_add(message_images) <= max_images;
        let fits_bytes = max_bytes == 0 || kept_bytes.saturating_add(message_bytes) <= max_bytes;

        if fits_count && fits_bytes {
            kept_images += message_images;
            kept_bytes = kept_bytes.saturating_add(message_bytes);
            continue;
        }

        // 整条消息的图片一起卸载，避免半图半文
        for block in blocks.iter_mut() {
            if let ContentBlock::Image { source } = block {
                *block = ContentBlock::Text {
                    text: placeholder(source, store),
                };
                offloaded += 1;
            }
        }
    }

    if offloaded > 0 {
        tracing::debug!(
            "图片卸载：本次请求移出 {} 张旧图（保留 {} 张 / {} 字节）",
            offloaded,
            kept_images,
            kept_bytes
        );
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image_message(caption: &str, data: &str) -> ChatMessage {
        ChatMessage::user_multimodal(caption, vec![("image/png".to_string(), data.to_string())])
    }

    fn test_store() -> AttachmentStore {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        AttachmentStore::with_dir(std::env::temp_dir().join(format!("sinocode-offload-{nanos}")))
    }

    fn image_count(messages: &[ChatMessage]) -> usize {
        messages
            .iter()
            .map(|m| match &m.content {
                MessageContent::Blocks(blocks) => blocks
                    .iter()
                    .filter(|b| matches!(b, ContentBlock::Image { .. }))
                    .count(),
                MessageContent::Text(_) => 0,
            })
            .sum()
    }

    fn contains_text(messages: &[ChatMessage], needle: &str) -> bool {
        messages.iter().any(|m| match &m.content {
            MessageContent::Text(t) => t.contains(needle),
            MessageContent::Blocks(blocks) => blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::Text { text } if text.contains(needle))),
        })
    }

    #[test]
    fn keeps_newest_images_and_offloads_older() {
        let messages = vec![
            image_message("old-1", "AAAA"),
            image_message("old-2", "BBBB"),
            image_message("new-1", "CCCC"),
            image_message("new-2", "DDDD"),
        ];

        let store = test_store();
        let projected = project_image_offload(messages.clone(), 2, 0, &store);

        assert_eq!(image_count(&projected), 2, "只应保留最新 2 张");
        assert!(
            contains_text(&projected, "图片已移出上下文"),
            "旧图应替换为文本占位符"
        );
        // 原图必须已落进附件仓库，占位符带可恢复 id
        let old_id = AttachmentStore::id_for("AAAA");
        assert!(
            contains_text(&projected, &format!("attachment_id=\"{old_id}\"")),
            "占位符必须带 attachment_id"
        );
        assert!(contains_text(&projected, "read_attachment"));
        assert_eq!(store.load_image(&old_id).unwrap().data, "AAAA");
        // 原始历史不受影响
        assert_eq!(image_count(&messages), 4, "投影不得修改原始 messages");
        assert!(contains_text(&messages, "old-1"), "原始 caption 必须保留");
    }

    #[test]
    fn respects_byte_budget() {
        // 每张 4 字节；预算 4 字节只够保留最新 1 张
        let messages = vec![image_message("old", "AAAA"), image_message("new", "BBBB")];
        let projected = project_image_offload(messages, 10, 4, &test_store());
        assert_eq!(image_count(&projected), 1);
        assert!(contains_text(&projected, "图片已移出上下文"));
    }

    #[test]
    fn zero_limits_offload_everything() {
        let messages = vec![image_message("a", "AAAA"), image_message("b", "BBBB")];
        let projected = project_image_offload(messages, 0, 0, &test_store());
        assert_eq!(image_count(&projected), 0);
        assert_eq!(
            projected
                .iter()
                .filter(|m| contains_text(std::slice::from_ref(*m), "图片已移出上下文"))
                .count(),
            2
        );
    }

    #[test]
    fn text_only_messages_are_unchanged() {
        let messages = vec![
            ChatMessage::user("普通文本"),
            ChatMessage::assistant("回复"),
        ];
        let projected = project_image_offload(messages.clone(), 4, 2 * 1024 * 1024, &test_store());
        assert_eq!(image_count(&projected), 0);
        assert!(contains_text(&projected, "普通文本"));
        assert!(!contains_text(&projected, "图片已移出上下文"));
    }

    #[test]
    fn url_images_count_toward_image_limit_but_not_bytes() {
        let mut with_url = ChatMessage::user_multimodal("url-image", vec![]);
        if let MessageContent::Blocks(blocks) = &mut with_url.content {
            blocks.push(ContentBlock::Image {
                source: ImageSource::Url {
                    url: "https://example.com/a.png".to_string(),
                },
            });
        }
        let messages = vec![with_url, image_message("new", "AAAA")];

        // 只保留 1 张：最新的是 image_message，URL 那张被卸载
        let projected = project_image_offload(messages, 1, 0, &test_store());
        assert_eq!(image_count(&projected), 1);
        assert!(contains_text(&projected, "url=https://example.com/a.png"));
    }
}
