//! RDP 会话状态机输出分发与帧投递辅助模块。
//!
//! 设计原理（Why）：将 `ActiveStageOutput` 协议响应刷写、终止/重激活识别与增量瓦片
//! 帧非阻塞投递从主事件循环 `loop_runner.rs` 中剥离，保持主循环聚焦于 `select!` 调度。

use crate::session::channel::{RdpImeStatus, RdpKeyboardIndicators, RdpOutput};
use crate::tiles::{FrameUpdate, TileExtractor};
use ironrdp_pdu::rdp::server_error_info::ErrorInfo;
use ironrdp_pdu::rdp::server_notifications::KeyboardIndicators;
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{ActiveStageOutput, GracefulDisconnectReason};
use ironrdp_tokio::FramedWrite;
use tokio::sync::mpsc;

/// 单步事件处理后的循环控制指令。
pub(crate) enum LoopAction {
    Continue,
    Reactivate,
    Stop,
}

/// 尝试向 UI 非阻塞投递增量瓦片帧；若帧通道已满则回收缓冲并保留脏位图等待下一拍合并。
pub(crate) fn flush_dirty_tiles(
    tile_extractor: &mut TileExtractor,
    canvas: &DecodedImage,
    frames_tx: &mpsc::Sender<FrameUpdate>,
) {
    if frames_tx.capacity() == 0 {
        return;
    }
    if let Some(update) = tile_extractor.extract_pending(canvas)
        && let Err(send_err) = frames_tx.try_send(update)
    {
        tile_extractor.recycle_frame(send_err.into_inner());
        return;
    }
    tile_extractor.commit_flushed();
}

/// 将状态机产出写回网络并通知 UI，同时识别重激活与远端终止信号。
pub(crate) async fn dispatch_stage_outputs<W: FramedWrite>(
    writer: &mut W,
    events_tx: &mpsc::Sender<RdpOutput>,
    outputs: &[ActiveStageOutput],
    server_error_info: Option<ErrorInfo>,
) -> LoopAction {
    if flush_network_responses(writer, outputs).await.is_err() {
        return LoopAction::Stop;
    }

    let mut need_reactivate = false;
    for out in outputs {
        match out {
            ActiveStageOutput::DeactivateAll => {
                need_reactivate = true;
            }
            ActiveStageOutput::Terminate(reason) => {
                let reason = server_error_info.map_or_else(
                    || graceful_disconnect_reason(reason),
                    |info| {
                        format!(
                            "服务端错误信息（错误码 0x{:08X}）：{}",
                            info.as_u32(),
                            info.description()
                        )
                    },
                );
                log::info!("远端服务器发起终止会话: {reason}");
                let _ = events_tx.send(RdpOutput::Disconnected { reason }).await;
                return LoopAction::Stop;
            }
            ActiveStageOutput::ServerStatus(status) => {
                let description = status.description().unwrap_or("未知状态");
                log::info!(
                    "RDP 服务端连接准备状态: {description}（代码 0x{:08X}）",
                    status.0
                );
                let _ = events_tx.try_send(RdpOutput::ServerStatus(description.to_string()));
            }
            ActiveStageOutput::KeyboardIndicators(indicators) => {
                let mapped = RdpKeyboardIndicators {
                    scroll_lock: indicators.contains(KeyboardIndicators::SCROLL_LOCK),
                    num_lock: indicators.contains(KeyboardIndicators::NUM_LOCK),
                    caps_lock: indicators.contains(KeyboardIndicators::CAPS_LOCK),
                    kana_lock: indicators.contains(KeyboardIndicators::KANA_LOCK),
                };
                log::debug!("RDP 键盘指示灯状态更新: {mapped:?}");
                let _ = events_tx.try_send(RdpOutput::KeyboardIndicators(mapped));
            }
            ActiveStageOutput::KeyboardImeStatus(status) => {
                let mapped = RdpImeStatus {
                    open: status.ime_state != 0,
                    conv_mode: status.ime_conv_mode,
                };
                log::debug!("RDP 输入法状态更新: {mapped:?}");
                let _ = events_tx.try_send(RdpOutput::KeyboardImeStatus(mapped));
            }
            ActiveStageOutput::PlaySound(sound) => {
                log::debug!("RDP 服务端请求播放提示音: {sound:?}");
            }
            _ => {}
        }
    }

    if need_reactivate {
        LoopAction::Reactivate
    } else {
        LoopAction::Continue
    }
}

/// 将协议层断开原因转换为面向用户的中文描述。
fn graceful_disconnect_reason(reason: &GracefulDisconnectReason) -> String {
    match reason {
        GracefulDisconnectReason::UserInitiated => "用户主动断开".to_string(),
        GracefulDisconnectReason::ServerInitiated => "服务端主动断开".to_string(),
        GracefulDisconnectReason::Other(detail) => detail.clone(),
    }
}

/// 将生成的响应帧批量刷入网络套接字。
pub(crate) async fn flush_network_responses<W: FramedWrite>(
    writer: &mut W,
    outputs: &[ActiveStageOutput],
) -> Result<(), std::io::Error> {
    for out in outputs {
        if let ActiveStageOutput::ResponseFrame(bytes) = out {
            writer.write_all(bytes).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_graphics::image_processing::PixelFormat;
    use std::future::Future;
    use std::pin::Pin;

    struct DummyWriter;

    impl FramedWrite for DummyWriter {
        type WriteAllFut<'a>
            = Pin<Box<dyn Future<Output = std::io::Result<()>> + 'a>>
        where
            Self: 'a;

        fn write_all<'a>(&'a mut self, _buf: &'a [u8]) -> Self::WriteAllFut<'a> {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn dispatch_recognizes_reactivate_and_terminate() {
        let mut writer = DummyWriter;
        let (events_tx, mut events_rx) = mpsc::channel(8);

        let action = dispatch_stage_outputs(
            &mut writer,
            &events_tx,
            &[ActiveStageOutput::DeactivateAll],
            None,
        )
        .await;
        assert!(matches!(action, LoopAction::Reactivate));

        let term_action = dispatch_stage_outputs(
            &mut writer,
            &events_tx,
            &[ActiveStageOutput::Terminate(
                GracefulDisconnectReason::UserInitiated,
            )],
            None,
        )
        .await;
        assert!(matches!(term_action, LoopAction::Stop));
        match events_rx.try_recv() {
            Ok(RdpOutput::Disconnected { reason }) => {
                assert_eq!(reason, "用户主动断开");
            }
            other => panic!("应收到中文断开原因，实际: {other:?}"),
        }
    }

    #[tokio::test]
    async fn dispatch_includes_server_error_info_in_disconnect_reason() {
        let mut writer = DummyWriter;
        let (events_tx, mut events_rx) = mpsc::channel(8);
        let error_info = ErrorInfo::from(0x0000_0007);

        let action = dispatch_stage_outputs(
            &mut writer,
            &events_tx,
            &[ActiveStageOutput::Terminate(
                GracefulDisconnectReason::Other("服务端终止".to_string()),
            )],
            Some(error_info),
        )
        .await;

        assert!(matches!(action, LoopAction::Stop));
        match events_rx.try_recv() {
            Ok(RdpOutput::Disconnected { reason }) => {
                assert!(reason.contains("0x00000007"));
                assert!(reason.contains("服务端错误信息"));
            }
            other => panic!("应收到带服务端错误码的断开原因，实际: {other:?}"),
        }
    }

    #[tokio::test]
    async fn dispatch_forwards_server_status_and_keyboard_notifications() {
        use ironrdp_pdu::rdp::server_notifications::{SetKeyboardImeStatusPdu, StatusCode};

        let mut writer = DummyWriter;
        let (events_tx, mut events_rx) = mpsc::channel(8);

        let action = dispatch_stage_outputs(
            &mut writer,
            &events_tx,
            &[
                ActiveStageOutput::ServerStatus(StatusCode(0x0000_0001)),
                ActiveStageOutput::KeyboardIndicators(
                    KeyboardIndicators::CAPS_LOCK | KeyboardIndicators::NUM_LOCK,
                ),
                ActiveStageOutput::KeyboardImeStatus(SetKeyboardImeStatusPdu {
                    unit_id: 0,
                    ime_state: 1,
                    ime_conv_mode: 0x09,
                }),
            ],
            None,
        )
        .await;

        assert!(matches!(action, LoopAction::Continue));
        assert!(matches!(
            events_rx.try_recv(),
            Ok(RdpOutput::ServerStatus(_))
        ));
        assert!(matches!(
            events_rx.try_recv(),
            Ok(RdpOutput::KeyboardIndicators(ind))
                if ind.caps_lock && ind.num_lock && !ind.scroll_lock && !ind.kana_lock
        ));
        assert!(matches!(
            events_rx.try_recv(),
            Ok(RdpOutput::KeyboardImeStatus(ime)) if ime.open && ime.conv_mode == 0x09
        ));
    }

    #[test]
    fn flush_dirty_tiles_recycles_on_backpressure() {
        let canvas = DecodedImage::new(PixelFormat::RgbA32, 256, 256);
        let mut extractor = TileExtractor::default();
        let (frames_tx, _frames_rx) = mpsc::channel(1);

        // 首次发送成功占用唯一槽位
        flush_dirty_tiles(&mut extractor, &canvas, &frames_tx);
        assert!(!extractor.has_pending());

        // 再次触发整帧重置（通道满），应保留脏状态且不递增 seq
        extractor.reset();
        flush_dirty_tiles(&mut extractor, &canvas, &frames_tx);
        assert!(extractor.has_pending());
        let retry = extractor.extract_pending(&canvas).expect("应可重试提取");
        assert_eq!(retry.seq, 2);
    }
}
