// =============================================================================
// SinoCode Server - P1-3 多客户端会话事件路由
// =============================================================================
// 每个会话一条 [`SessionBus`]：
// - 环形缓冲保留最近 [`RING_BUFFER_CAPACITY`] 个事件，支持 Last-Event-ID 回放；
// - 多个 attachment（外部 SSE 客户端）各自持有容量
//   [`ATTACHMENT_CHANNEL_CAPACITY`] 的 mpsc，慢消费者被单独断开不影响他人；
// - 路由器只依赖 [`Arc<SharedSseEvent>`]，不持有 Agent/会话实体（见计划 §5.1）。
//
// 顺序约定：/chat 发起连接由 chat.rs 的 forwarder 先行投递（行为不变），
// 随后才调用 publish；发起连接不在 attachment 注册表中，因此不会重复收事件。
//
// 扇出共享（对照 Pi `agent.ts:619-621` 的引用传递）：事件体只在
// [`SharedSseEvent::new`] 里序列化一次，ring / attachments / replay 全部只
// 克隆 Arc，不再 N+2 次深拷贝大 String 载荷。
// =============================================================================

use crate::types::SharedSseEvent;
#[cfg(test)]
use crate::types::SseEvent;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{self, error::TrySendError, Receiver};

/// 每会话环形回放缓冲容量（最近 N 个事件可断线补发）
pub const RING_BUFFER_CAPACITY: usize = 256;
/// 单 attachment 的实时事件通道容量；满则断开该 attachment
pub const ATTACHMENT_CHANNEL_CAPACITY: usize = 128;
/// 空闲总线回收阈值：无在线 attachment 且超过该时长无事件/attach/detach 活动时，
/// 总线连同其环形回放缓冲被移除（保留足够长的 Last-Event-ID 断线重连窗口）。
pub const IDLE_BUS_TTL: Duration = Duration::from_secs(30 * 60);

/// 投递给 attachment 的事件（带会话内单调递增序号）
#[derive(Debug, Clone)]
pub struct RoutedEvent {
    /// 会话内单调递增序号（从 1 开始）
    pub seq: u64,
    /// 共享事件载荷（`Arc` 克隆，事件体不复制）
    pub event: Arc<SharedSseEvent>,
}

/// 单会话内部状态（std::sync::Mutex：所有操作均为无 await 的短临界区）
struct BusInner {
    /// 环形事件缓冲（seq 单调；只存 Arc）
    ring: VecDeque<(u64, Arc<SharedSseEvent>)>,
    /// 下一个事件序号
    next_seq: u64,
    /// 已 attach 的客户端
    attachments: HashMap<String, mpsc::Sender<RoutedEvent>>,
    /// 因缓冲满被断开的 attachment 计数（诊断用）
    dropped_attachments: u64,
    /// 最后一次活动时间（publish / attach / detach），用于空闲总线回收
    last_activity: Instant,
}

/// 单会话事件总线
pub struct SessionBus {
    inner: Mutex<BusInner>,
}

impl SessionBus {
    #[cfg(test)]
    fn new() -> Self {
        Self::new_with_next_seq(1)
    }

    /// 以指定的下一个 seq 创建总线（空闲回收后重建时续号，见路由器）。
    fn new_with_next_seq(start_seq: u64) -> Self {
        Self {
            inner: Mutex::new(BusInner {
                ring: VecDeque::with_capacity(RING_BUFFER_CAPACITY),
                next_seq: start_seq.max(1),
                attachments: HashMap::new(),
                dropped_attachments: 0,
                last_activity: Instant::now(),
            }),
        }
    }

    /// 下一个将要分配的 seq（回收总线时保存，重建时续号）。
    fn next_seq(&self) -> u64 {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.next_seq
    }

    /// 发布一个事件：分配 seq、写环形缓冲、fan-out 给全部 attachment。
    ///
    /// 慢消费者（通道满）或已失效的 sender 会被当场摘除，不影响其他客户端。
    /// 同步无 await，可在同步上下文与异步任务中直接调用。
    ///
    /// 入参仍是 `SseEvent`，事件体在此**唯一一次**序列化后包成 `Arc`，ring 与
    /// 所有 attachment 拿到的都是 `Arc::clone()`（O(1)），不再逐客户端深拷贝。
    ///
    /// 生产路径走 [`Self::publish_shared`]（forwarder 已包装好共享载荷）；
    /// 本方法保留给直接持有 `SseEvent` 的生产者，以及路由器的单元测试。
    #[cfg(test)]
    pub fn publish(&self, event: SseEvent) -> u64 {
        self.publish_shared(Arc::new(SharedSseEvent::new(event)))
    }

    /// [`Self::publish`] 的共享载荷版本：直接分发已经序列化好的事件。
    fn publish_shared(&self, shared: Arc<SharedSseEvent>) -> u64 {
        let mut dead: Vec<String> = Vec::new();
        let seq = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.last_activity = Instant::now();
            let seq = inner.next_seq;
            inner.next_seq += 1;
            inner.ring.push_back((seq, Arc::clone(&shared)));
            if inner.ring.len() > RING_BUFFER_CAPACITY {
                inner.ring.pop_front();
            }
            let routed = RoutedEvent { seq, event: shared };
            for (id, tx) in inner.attachments.iter() {
                if let Err(TrySendError::Full(_) | TrySendError::Closed(_)) =
                    tx.try_send(routed.clone())
                {
                    dead.push(id.clone());
                }
            }
            for id in &dead {
                if inner.attachments.remove(id).is_some() {
                    inner.dropped_attachments += 1;
                }
            }
            seq
        };
        if !dead.is_empty() {
            tracing::debug!(
                "会话事件总线已摘除 {} 个失效/过慢 attachment: {:?}",
                dead.len(),
                dead
            );
        }
        seq
    }

    /// 建立 attachment，并按 `replay_after`（Last-Event-ID）做历史补发。
    ///
    /// 返回 (接收端, 是否需要先发 ReplayUnavailable 及其最旧 seq)。
    /// 补发事件会在实时事件之前进入同一通道，顺序天然有保证。
    #[cfg(test)]
    fn attach(
        &self,
        attachment_id: &str,
        replay_after: u64,
    ) -> (Receiver<RoutedEvent>, Option<u64>) {
        let (_id, rx, unavailable) = self.attach_unique(attachment_id.to_string(), replay_after);
        (rx, unavailable)
    }

    /// [`Self::attach`] 的原子查重版本（审计 #8）。
    ///
    /// 旧路由器在锁外查重、随后在 `attach` 里再次加锁插入，两步之间可以插入
    /// 另一个同 ID 的 attach：两者都通过查重，后者 `HashMap::insert` 覆盖前者
    /// 的 sender，前一个客户端被静默断流。这里把「查重 → 补发 → 插入」放进
    /// 同一个 `inner` 临界区，并返回最终使用的 attachment_id。
    fn attach_unique(
        &self,
        desired_id: String,
        replay_after: u64,
    ) -> (String, Receiver<RoutedEvent>, Option<u64>) {
        let (tx, rx) = mpsc::channel(ATTACHMENT_CHANNEL_CAPACITY);
        let (attachment_id, replay_unavailable) = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.last_activity = Instant::now();
            let attachment_id = if inner.attachments.contains_key(&desired_id) {
                uuid::Uuid::new_v4().to_string()
            } else {
                desired_id
            };

            let oldest = inner.ring.front().map(|(seq, _)| *seq);
            // 缺口判定：客户端要 from+1，而缓冲最旧已大于它 → 中间事件永久丢失。
            // 缓冲为空时（含空闲回收后依赖 next_seq 续号重建）若 next_seq > after+1，
            // 说明 after 之后发布过的事件都已被丢弃，同样是缺口。
            // `after + 1` 在 after == u64::MAX 时会溢出（debug 构建 panic，
            // release 回绕成 0 把「无缺口」误判为有缺口），改用 saturating_add。
            let gap = match (replay_after, oldest) {
                (0, _) => false,
                (after, Some(oldest)) => oldest > after.saturating_add(1),
                (after, None) => inner.next_seq > after.saturating_add(1),
            };
            // 即使无缺口，待补发数量超过通道容量也无法安全交付，按不可补全处理。
            // 补发与实时事件共用同一通道：补发恰好占满容量时通道零余量，
            // 紧接着的实时事件 try_send 立即 Full → attachment 被当场摘除，
            // 补发完即断流、后续实时事件全丢。故留出实时事件余量。
            let replay_count = inner
                .ring
                .iter()
                .filter(|(seq, _)| *seq > replay_after)
                .count();
            // 只在真正需要补发时（replay_after>0）检查容量：全新连接不补发，
            // 通道本就空着，不应因 ring 里历史事件多而误报 ReplayUnavailable。
            let unavailable =
                gap || (replay_after > 0 && replay_count >= ATTACHMENT_CHANNEL_CAPACITY);

            if !unavailable && replay_after > 0 {
                for (seq, event) in inner.ring.iter() {
                    if *seq > replay_after {
                        // 上面已校验总量不超过通道容量，正常情况下不会 Full。
                        // 回放同样只克隆 Arc，不复制事件体。
                        if tx
                            .try_send(RoutedEvent {
                                seq: *seq,
                                event: Arc::clone(event),
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
            let oldest_available = oldest.unwrap_or(inner.next_seq);
            // 查重与插入同一临界区：并发同 ID 不会互相覆盖（#8）
            inner.attachments.insert(attachment_id.clone(), tx);
            (
                attachment_id,
                unavailable.then_some(oldest_available).or(None),
            )
        };
        (attachment_id, rx, replay_unavailable)
    }

    /// 摘除一个 attachment，返回它是否存在（幂等：不存在返回 false）
    fn detach(&self, attachment_id: &str) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.last_activity = Instant::now();
        inner.attachments.remove(attachment_id).is_some()
    }

    /// 刷新最后活动时间（bus_for 命中已有总线的快路径使用）
    fn touch(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.last_activity = Instant::now();
    }

    /// 是否可回收：没有任何在线 attachment，且距最后活动已超过 `ttl`
    fn is_idle(&self, now: Instant, ttl: Duration) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.attachments.is_empty() && now.saturating_duration_since(inner.last_activity) >= ttl
    }

    /// 当前在线 attachment 数（测试/诊断用）
    #[cfg(test)]
    pub fn attachment_count(&self) -> usize {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.attachments.len()
    }

    /// 累计因慢/失效被断开的 attachment 数（测试与诊断用）
    #[cfg(test)]
    pub fn dropped_attachments(&self) -> u64 {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.dropped_attachments
    }

    /// 缓冲中现存最旧事件 seq（测试用）
    #[cfg(test)]
    pub fn oldest_seq(&self) -> Option<u64> {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.ring.front().map(|(seq, _)| *seq)
    }
}

/// 全部会话的事件路由器（AppState 持有 `Arc<SessionEventRouter>`）
#[derive(Default)]
pub struct SessionEventRouter {
    buses: Mutex<HashMap<String, Arc<SessionBus>>>,
    /// 已回收空闲总线的下一个 seq：空闲 TTL 回收后重建的总线从这里续号，
    /// 否则 Last-Event-ID 断线重连会看到 seq 归零（#8）。
    retired_next_seq: Mutex<HashMap<String, u64>>,
}

/// 从总线映射里摘除空闲总线，返回 (session_id, 下一个 seq) 供续号表保存。
fn retire_idle(
    buses: &mut HashMap<String, Arc<SessionBus>>,
    now: Instant,
    ttl: Duration,
) -> Vec<(String, u64)> {
    let mut retired = Vec::new();
    buses.retain(|id, bus| {
        if bus.is_idle(now, ttl) {
            retired.push((id.clone(), bus.next_seq()));
            false
        } else {
            true
        }
    });
    retired
}

impl SessionEventRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// 获取（或惰性创建）某会话的总线
    ///
    /// 创建新条目时顺带回收空闲总线（无在线 attachment 且超过 [`IDLE_BUS_TTL`]），
    /// 防止按会话的事件总线映射与环形回放缓冲只增不减。
    fn bus_for(&self, session_id: &str) -> Arc<SessionBus> {
        self.bus_for_at(session_id, Instant::now())
    }

    /// `bus_for` 的可注入时钟版本（`now` 仅用于空闲判定；测试用它推进时间）
    fn bus_for_at(&self, session_id: &str, now: Instant) -> Arc<SessionBus> {
        let mut buses = self.buses.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(bus) = buses.get(session_id) {
            // 刷新活动时间：防止被别的会话插入时的回收误删（即使刚被取走句柄）
            bus.touch();
            return Arc::clone(bus);
        }
        // 只能走 retire_idle：它同时把被回收总线的 next_seq 记进 retired_next_seq。
        // 旧实现在此之前先 `buses.retain(!is_idle)` 删掉空闲条目，retire_idle 随后
        // 已无条目可删 → retired 恒空 → 续号表永远写不进，重建总线 seq 归零。
        let retired = retire_idle(&mut buses, now, IDLE_BUS_TTL);
        let start_seq = {
            let mut seq_map = self
                .retired_next_seq
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            for (id, next) in retired {
                seq_map.insert(id, next);
            }
            seq_map.get(session_id).copied().unwrap_or(1)
        };
        let bus = Arc::new(SessionBus::new_with_next_seq(start_seq));
        buses.insert(session_id.to_string(), Arc::clone(&bus));
        bus
    }

    /// 回收空闲总线，返回回收数量（测试直接驱动；生产走 `bus_for` 插入时回收）
    #[cfg(test)]
    fn prune_idle(&self, now: Instant, ttl: Duration) -> usize {
        let mut buses = self.buses.lock().unwrap_or_else(|p| p.into_inner());
        let before = buses.len();
        let retired = retire_idle(&mut buses, now, ttl);
        let removed = before - buses.len();
        if !retired.is_empty() {
            let mut seq_map = self
                .retired_next_seq
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            for (id, next) in retired {
                seq_map.insert(id, next);
            }
        }
        removed
    }

    /// 当前持有总线条目数（测试/诊断用）
    #[cfg(test)]
    pub fn bus_count(&self) -> usize {
        let buses = self.buses.lock().unwrap_or_else(|p| p.into_inner());
        buses.len()
    }

    /// 向会话发布事件（总线不存在时惰性创建）。
    ///
    /// 生产路径走 [`Self::publish_shared`]；本便捷入口供路由器单测使用。
    #[cfg(test)]
    pub fn publish(&self, session_id: &str, event: SseEvent) -> u64 {
        self.bus_for(session_id).publish(event)
    }

    /// 向会话发布**已共享**的事件（总线不存在时惰性创建）。
    ///
    /// /chat 的 forwarder 用它把同一个 `Arc<SharedSseEvent>` 同时交给发起连接
    /// 与附件路由：事件体只序列化一次，两条流共用，见 chat.rs 的单触点双发注释。
    pub fn publish_shared(&self, session_id: &str, shared: Arc<SharedSseEvent>) -> u64 {
        self.bus_for(session_id).publish_shared(shared)
    }

    /// attach 到某会话。
    ///
    /// - `attachment_id` 缺省时服务端生成 UUID；极小概率撞号则重新生成；
    /// - `replay_after` 为 Last-Event-ID（0 表示不回放）。
    ///
    /// 返回 (attachment_id, 接收端, replay_unavailable 的最旧 seq)。
    pub fn attach(
        &self,
        session_id: &str,
        attachment_id: Option<String>,
        replay_after: u64,
    ) -> (String, Receiver<RoutedEvent>, Option<u64>) {
        let bus = self.bus_for(session_id);
        let id = attachment_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        // 查重与插入由 SessionBus::attach_unique 在同一临界区原子完成（#8）
        bus.attach_unique(id, replay_after)
    }

    /// 摘除指定 attachment（幂等）
    pub fn detach(&self, session_id: &str, attachment_id: &str) -> bool {
        let buses = self.buses.lock().unwrap_or_else(|p| p.into_inner());
        match buses.get(session_id) {
            Some(bus) => bus.detach(attachment_id),
            None => false,
        }
    }

    /// 会话删除时整体移除总线（释放环形缓冲）
    pub fn remove_session(&self, session_id: &str) {
        {
            let mut buses = self.buses.lock().unwrap_or_else(|p| p.into_inner());
            buses.remove(session_id);
        }
        self.retired_next_seq
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(session_id);
    }

    /// 会话在线 attachment 数（测试/诊断用，总线不存在返回 0）
    #[cfg(test)]
    pub fn attachment_count(&self, session_id: &str) -> usize {
        let buses = self.buses.lock().unwrap_or_else(|p| p.into_inner());
        buses
            .get(session_id)
            .map_or(0, |bus| bus.attachment_count())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(text: &str) -> SseEvent {
        SseEvent::Token {
            content: text.to_string(),
        }
    }

    async fn recv_seq(rx: &mut Receiver<RoutedEvent>) -> Option<(u64, String)> {
        rx.recv().await.map(|r| {
            let content = match r.event.event.as_ref() {
                SseEvent::Token { content } => content.clone(),
                other => format!("{other:?}"),
            };
            (r.seq, content)
        })
    }

    /// 测试 3：两个 attachment 收到相同的有序事件且 seq 一致
    #[tokio::test]
    async fn test_fan_out_two_attachments_ordered_with_shared_seq() {
        let router = SessionEventRouter::new();
        let (id_a, mut rx_a, _) = router.attach("s1", None, 0);
        let (id_b, mut rx_b, _) = router.attach("s1", None, 0);
        assert_ne!(id_a, id_b);
        assert_eq!(router.attachment_count("s1"), 2);

        for i in 1..=5 {
            let seq = router.publish("s1", token(&format!("e{i}")));
            assert_eq!(seq, i);
        }

        for i in 1..=5 {
            let (seq_a, text_a) = recv_seq(&mut rx_a).await.unwrap();
            let (seq_b, text_b) = recv_seq(&mut rx_b).await.unwrap();
            assert_eq!(seq_a, i as u64);
            assert_eq!(seq_b, i as u64);
            assert_eq!(text_a, format!("e{i}"));
            assert_eq!(text_b, format!("e{i}"));
        }
    }

    /// 测试 4：Last-Event-ID 断线重连只收增量
    #[tokio::test]
    async fn test_replay_only_events_after_last_event_id() {
        let router = SessionEventRouter::new();
        for i in 1..=5 {
            router.publish("s2", token(&format!("e{i}")));
        }
        // 重连：客户端已收到 seq=3，应只补发 4、5
        let (_id, mut rx, unavailable) = router.attach("s2", None, 3);
        assert!(unavailable.is_none());
        assert_eq!(recv_seq(&mut rx).await.unwrap(), (4, "e4".to_string()));
        assert_eq!(recv_seq(&mut rx).await.unwrap(), (5, "e5".to_string()));

        // 之后实时事件继续
        router.publish("s2", token("e6"));
        assert_eq!(recv_seq(&mut rx).await.unwrap(), (6, "e6".to_string()));
    }

    /// 测试 4：seq 过旧（超出环形缓冲）→ ReplayUnavailable，实时事件不受影响
    #[tokio::test]
    async fn test_replay_unavailable_when_seq_too_old() {
        let bus = SessionBus::new();
        // 制造超过环形容量的事件，最旧 seq 应前移
        for i in 1..=(RING_BUFFER_CAPACITY as u64 + 10) {
            bus.publish(token(&format!("e{i}")));
        }
        let oldest = bus.oldest_seq().unwrap();
        assert_eq!(oldest, 11);

        // 客户端只收到 seq=2，缓冲已从 11 开始 → 缺口
        let (mut rx, unavailable) = bus.attach("client-a", 2);
        assert_eq!(unavailable, Some(oldest));
        // 补发被跳过：下一条只能是新的实时事件
        bus.publish(token("live"));
        let (seq, text) = recv_seq(&mut rx).await.unwrap();
        assert_eq!(seq, RING_BUFFER_CAPACITY as u64 + 11);
        assert_eq!(text, "live");
    }

    /// 测试 5：慢消费者（通道满）被单独断开，不影响另一 attachment
    #[tokio::test]
    async fn test_slow_consumer_disconnected_without_affecting_others() {
        let bus = SessionBus::new();
        let (mut rx_slow, _) = bus.attach("slow", 0);
        let (mut rx_fast, _) = bus.attach("fast", 0);
        assert_eq!(bus.attachment_count(), 2);

        // 慢客户端从不接收；每次发布后排空快客户端通道
        let mut last_seq = 0;
        for i in 1..=(ATTACHMENT_CHANNEL_CAPACITY as u64 + 5) {
            last_seq = bus.publish(token(&format!("e{i}")));
            while rx_fast.try_recv().is_ok() {}
        }

        // 慢客户端已被摘除且计入诊断计数；快客户端仍在线
        assert_eq!(bus.attachment_count(), 1);
        assert_eq!(bus.dropped_attachments(), 1);

        // 快客户端继续收到摘除后发布的新事件
        let next_seq = last_seq + 1;
        bus.publish(token("after-drop"));
        let (seq, text) = recv_seq(&mut rx_fast).await.unwrap();
        assert_eq!(seq, next_seq);
        assert_eq!(text, "after-drop");

        // 慢客户端：通道内已缓存的事件仍可被排空，全部取完后收到关闭（None）
        let mut received_after_drop = 0;
        while rx_slow.recv().await.is_some() {
            received_after_drop += 1;
        }
        assert!(received_after_drop <= ATTACHMENT_CHANNEL_CAPACITY);
    }

    /// 回归：补发恰好占满 attachment 通道容量时，必须按不可补全处理，
    /// 否则通道零余量，紧接着的实时事件 try_send 会 Full 并把该 attachment 摘除。
    #[tokio::test]
    async fn test_replay_filling_channel_reserves_room_for_live_events() {
        let bus = SessionBus::new();
        for i in 1..=ATTACHMENT_CHANNEL_CAPACITY as u64 {
            bus.publish(token(&format!("e{i}")));
        }
        // replay_after=1 → 待补发 127 条，留 1 个实时事件余量，可安全补发
        let (_rx, unavailable) = bus.attach("almost-full", 1);
        assert!(unavailable.is_none());

        // 再发一条使 replay_after=1 的待补发数达到 128 = 通道容量
        bus.publish(token("extra")); // seq=129
        let (_rx3, unavailable3) = bus.attach("fill-cap", 1);
        assert!(
            unavailable3.is_some(),
            "待补发数量等于通道容量时必须判不可补全，留出实时事件余量"
        );

        // 全新连接（replay_after=0）即使 ring 已满也不应误报不可用，且后续实时事件可达
        let (mut rx2, unavailable2) = bus.attach("fresh", 0);
        assert!(unavailable2.is_none(), "全新连接不补发，不应误报不可补全");
        bus.publish(token("live")); // seq=130
        assert_eq!(recv_seq(&mut rx2).await.unwrap(), (130, "live".to_string()));
    }

    /// 回归：Last-Event-ID = u64::MAX 时缺口判定不得溢出 panic，且报警不可补全
    #[tokio::test]
    async fn test_replay_after_max_u64_does_not_overflow() {
        let bus = SessionBus::new();
        bus.publish(token("e1"));
        let (mut rx, _) = bus.attach("max-id", u64::MAX);
        // 无缺口（最旧 seq=1 不大于 u64::MAX），不补发；下一条实时事件正常送达
        bus.publish(token("live"));
        assert_eq!(recv_seq(&mut rx).await.unwrap(), (2, "live".to_string()));
    }

    /// detach 幂等；remove_session 后总线消失
    #[tokio::test]
    async fn test_detach_idempotent_and_remove_session() {
        let router = SessionEventRouter::new();
        let (id, _rx, _) = router.attach("s3", None, 0);
        assert!(router.detach("s3", &id));
        assert!(!router.detach("s3", &id));
        assert!(!router.detach("missing-session", &id));
        assert_eq!(router.attachment_count("s3"), 0);

        router.remove_session("s3");
        assert_eq!(router.attachment_count("s3"), 0);
    }

    /// 自定义 attachment_id 被尊重
    #[tokio::test]
    async fn test_explicit_attachment_id_respected() {
        let router = SessionEventRouter::new();
        let (id, _rx, _) = router.attach("s4", Some("client-123".to_string()), 0);
        assert_eq!(id, "client-123");
        assert!(router.detach("s4", "client-123"));
    }

    /// 回归：长连接断开（detach）后，反复建/断会话不会让总线映射与环形缓冲只增不减；
    /// 空闲 TTL 内保留回放缓冲，超过后回收，在线 attachment 的总线永不回收。
    #[tokio::test]
    async fn test_idle_buses_pruned_after_attachments_detach() {
        let router = SessionEventRouter::new();
        for round in 0..50 {
            let sid = format!("s-{round}");
            let (id, _rx, _) = router.attach(&sid, None, 0);
            router.publish(&sid, token("e1"));
            assert!(router.detach(&sid, &id));
            assert_eq!(router.attachment_count(&sid), 0);
        }
        // detach 后总线仍在（保留 Last-Event-ID 回放窗口）
        assert_eq!(router.bus_count(), 50);

        // 另建一个在线附件，验证有订阅者的总线不被回收
        let (live_id, _live_rx, _) = router.attach("live", None, 0);

        // TTL 内不回收
        assert_eq!(router.prune_idle(Instant::now(), IDLE_BUS_TTL), 0);
        assert_eq!(router.bus_count(), 51);

        // 超过 TTL：50 个空闲总线全部回收，在线的那条保留
        let later = Instant::now() + IDLE_BUS_TTL + Duration::from_secs(1);
        assert_eq!(router.prune_idle(later, IDLE_BUS_TTL), 50);
        assert_eq!(router.bus_count(), 1);
        assert_eq!(router.attachment_count("live"), 1);

        // 回收后重新 attach 仍可用（惰性重建，seq 续号不归零）
        assert!(router.detach("live", &live_id));
        let (_id, mut rx, unavailable) = router.attach("s-0", None, 0);
        assert!(unavailable.is_none());
        assert_eq!(router.publish("s-0", token("x")), 2);
        assert_eq!(recv_seq(&mut rx).await.unwrap(), (2, "x".to_string()));
    }

    /// 回归（2026-12-22 审计 #8）：同 ID 并发 attach 时查重与插入必须原子。
    /// 旧实现锁外查重、锁内插入，并发下会拿到同一个 attachment_id 并互相覆盖。
    #[tokio::test]
    async fn test_duplicate_attachment_ids_are_atomic_under_concurrency() {
        use std::sync::Barrier;

        const THREADS: usize = 16;
        for _round in 0..20 {
            let router = Arc::new(SessionEventRouter::new());
            let barrier = Arc::new(Barrier::new(THREADS));
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    let router = router.clone();
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        barrier.wait();
                        router.attach("s", Some("dup-id".to_string()), 0).0
                    })
                })
                .collect();
            let mut ids: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();
            ids.sort();
            ids.dedup();
            assert_eq!(
                ids.len(),
                THREADS,
                "并发 attach 必须各自拿到唯一 attachment_id"
            );
            assert_eq!(
                router.attachment_count("s"),
                THREADS,
                "同 ID 并发 attach 不得互相覆盖导致通道丢失"
            );
            assert!(
                ids.iter().filter(|id| id.as_str() == "dup-id").count() <= 1,
                "显式 ID 只能被一个客户端保留"
            );
        }
    }

    /// 回归（2026-12-22 审计 #8）：空闲回收后 seq 必须续号，Last-Event-ID 语义不归零。
    #[tokio::test]
    async fn test_seq_continues_after_idle_prune() {
        let router = SessionEventRouter::new();
        let (id, _rx, _) = router.attach("s9", None, 0);
        assert_eq!(router.publish("s9", token("e1")), 1);
        assert_eq!(router.publish("s9", token("e2")), 2);
        assert!(router.detach("s9", &id));

        let later = Instant::now() + IDLE_BUS_TTL + Duration::from_secs(1);
        assert_eq!(router.prune_idle(later, IDLE_BUS_TTL), 1);

        // 回收后用 Last-Event-ID=2 重连：seq 必须续号（旧实现归零成 1）
        let (_id, mut rx, unavailable) = router.attach("s9", None, 2);
        assert!(
            unavailable.is_none(),
            "客户端已拿到最新 seq，不应报回放缺口"
        );
        assert_eq!(router.publish("s9", token("e3")), 3);
        assert_eq!(recv_seq(&mut rx).await.unwrap(), (3, "e3".to_string()));

        // 回收期间丢失事件（Last-Event-ID 落后且缓冲为空）应报缺口
        let (id2, _rx2, _) = router.attach("s9b", None, 0);
        assert_eq!(router.publish("s9b", token("a")), 1);
        assert_eq!(router.publish("s9b", token("b")), 2);
        assert!(router.detach("s9b", &id2));
        let later2 = Instant::now() + IDLE_BUS_TTL + Duration::from_secs(1);
        assert_eq!(router.prune_idle(later2, IDLE_BUS_TTL), 1);
        let (_id, _rx, unavailable) = router.attach("s9b", None, 1);
        assert_eq!(
            unavailable,
            Some(3),
            "丢失的 seq=2 已不在缓冲中，应报缺口并给出下一 seq"
        );
    }

    /// 回归（2026-12-23 审计）：生产路径 `bus_for_at` 回收空闲总线后必须续号。
    /// 旧实现在 retire_idle 之前先 retain 删掉空闲条目，续号表永远写不进。
    #[tokio::test]
    async fn test_bus_for_at_continues_seq_after_idle_prune() {
        let router = SessionEventRouter::new();
        let (id, _rx, _) = router.attach("sA", None, 0);
        assert_eq!(router.publish("sA", token("e1")), 1);
        assert_eq!(router.publish("sA", token("e2")), 2);
        assert!(router.detach("sA", &id));

        // 时钟推进到 TTL 之后，插入另一个会话触发生产路径回收
        let later = Instant::now() + IDLE_BUS_TTL + Duration::from_secs(1);
        let _other = router.bus_for_at("sB", later);
        assert!(
            !router.buses.lock().unwrap().contains_key("sA"),
            "空闲总线应被回收"
        );

        // 回收后重建：seq 必须从 3 续号，而不是归零成 1
        let (_id2, mut rx, unavailable) = router.attach("sA", None, 2);
        assert!(
            unavailable.is_none(),
            "客户端已拿到最新 seq，不应报回放缺口"
        );
        assert_eq!(router.publish("sA", token("e3")), 3);
        assert_eq!(recv_seq(&mut rx).await.unwrap(), (3, "e3".to_string()));
    }

    /// 生产路径：插入新会话总线时顺带回收已过 TTL 的空闲总线
    #[tokio::test]
    async fn test_bus_for_insert_prunes_idle_buses() {
        let router = SessionEventRouter::new();
        let (id, _rx, _) = router.attach("old", None, 0);
        assert!(router.detach("old", &id));
        assert_eq!(router.bus_count(), 1);

        // 时钟推进到 TTL 之后，新会话插入条目时旧空闲总线被回收
        let later = Instant::now() + IDLE_BUS_TTL + Duration::from_secs(1);
        let _new_bus = router.bus_for_at("new", later);
        assert_eq!(router.bus_count(), 1);
        assert!(!router.buses.lock().unwrap().contains_key("old"));
        assert!(router.buses.lock().unwrap().contains_key("new"));
    }
}
