//! RDP EGFX（MS-RDPEGFX）图形管线回调、扩展能力集与并行瓦片解码执行器。

use ironrdp_egfx::client::{BitmapUpdate, GraphicsPipelineHandler};
use ironrdp_egfx::pdu::{CapabilitySet, Guid};
use ironrdp_graphics::progressive::{TileExecutor, TileJob};
use std::sync::atomic::AtomicBool;

/// EGFX（MS-RDPEGFX）图形管线事件监听器，记录协商能力并确认首帧解码路径。
#[derive(Default)]
pub(crate) struct TransomGfxHandler {
    logged_first_frame: AtomicBool,
}

impl GraphicsPipelineHandler for TransomGfxHandler {
    fn on_capabilities_confirmed(&mut self, caps: &CapabilitySet) {
        log::info!("RDP EGFX 图形管线能力协商完成: {caps:?}");
    }

    fn on_bitmap_updated(&mut self, update: &BitmapUpdate) {
        if !self
            .logged_first_frame
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            log::info!(
                "RDP EGFX 首帧解码完成，编解码器: {:?}，区域: {}x{}",
                update.codec_id,
                update.width,
                update.height
            );
        }
    }
}

/// Windows App 默认使用的 EGFX 编码器全局上下文 GUID。
const EGFX_ENCODER_GLOBAL_CONTEXT: Guid = Guid::from_fields(
    0x6975_4bc2,
    0x6052,
    0x4a43,
    [0x92, 0x61, 0xbc, 0x80, 0x31, 0x0f, 0xa8, 0x29],
);

/// Windows App 在未配置本地上下文时使用的 EGFX 编码器本地上下文 GUID。
const EGFX_ENCODER_LOCAL_CONTEXT: Guid = Guid::from_fields(
    0xfa65_5af7,
    0x3bcb,
    0x4415,
    [0x82, 0x59, 0x22, 0x46, 0x6f, 0x56, 0x1e, 0x99],
);

/// 构造 EGFX v12 扩展能力集；当前无 H.264 解码器时由 IronRDP 自动过滤 AVC 能力。
pub(crate) fn egfx_extended_capabilities() -> Vec<CapabilitySet> {
    vec![
        CapabilitySet::V12_1 {
            global_context: EGFX_ENCODER_GLOBAL_CONTEXT,
            local_context: EGFX_ENCODER_LOCAL_CONTEXT,
        },
        CapabilitySet::V12_2 {
            global_context: EGFX_ENCODER_GLOBAL_CONTEXT,
            local_context: EGFX_ENCODER_LOCAL_CONTEXT,
        },
    ]
}

/// 基于作用域线程的 RFX Progressive 瓦片并行执行器。
///
/// 设计原理（Why）：`TileExecutor` 的作业借用当前解码调用栈，无法安全跨线程发送到
/// 常驻线程池；`std::thread::scope` 允许直接借用瓦片作业并保证作用域退出前全部回收，
/// 无需引入额外线程池依赖或脱缰任务。代价是每个包含多个瓦片的 REGION 会创建有限数量的
/// 短生命周期线程，因此将并行度限制在 8 以内，避免高核数机器上过度调度。
pub(crate) struct ParallelProgressiveTileExecutor {
    workers: usize,
}

impl ParallelProgressiveTileExecutor {
    pub(crate) fn new() -> Self {
        let workers = std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(1)
            .clamp(1, 8);
        Self { workers }
    }
}

impl TileExecutor for ParallelProgressiveTileExecutor {
    fn run(&self, jobs: &mut [TileJob<'_>]) {
        if self.workers <= 1 || jobs.len() <= 1 {
            for job in jobs {
                job.run();
            }
            return;
        }

        let workers = self.workers.min(jobs.len());
        let chunk_size = jobs.len().div_ceil(workers);
        std::thread::scope(|scope| {
            for chunk in jobs.chunks_mut(chunk_size) {
                scope.spawn(move || {
                    for job in chunk {
                        job.run();
                    }
                });
            }
        });
    }
}
