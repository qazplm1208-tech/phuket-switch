//! 推理代理的图片、Files 和 Responses 本地音视频接口。
//!
//! 普通请求调用 prepare；需要执行客户端回调的 HTTP / WebSocket 代理改为调用
//! let mut video = media::prepare_scoped(core, provider, &mut body, prior).await?;
//! prior 为同一条 WebSocket 上一轮成功完成的 Option<&VideoSession>，HTTP 传 None。
//! 只对未跨协议转换的 Responses 请求调用。video.is_empty() 时保持原有流式透传。
//! 非空时收齐本轮 JSON 或 SSE / WS 的 response.completed.response 和
//! response.output_item.done.item 列表，调用：
//! if video.advance(core, &mut body, &response, &items).await? { continue; }
//! true 表示已把 body 改成下一轮，仍向原供应商发送，不交付中间轮、不重试。
//! false 时交付最终响应；成功后可将 video 作为下一次 prior。失败事件直接透传。
//! 不要根据调用方提交的 video_id 建立授权，也不要把授权跨连接保存。

mod bridge;
mod callbacks;
mod ffmpeg;
mod files;
mod images;
mod local;
mod transport;

pub use bridge::{prepare, prepare_scoped};
pub use callbacks::{MAX_VIDEO_TOOL_ROUNDS, VideoSession};
pub use transport::forward;

#[cfg(test)]
mod tests;
