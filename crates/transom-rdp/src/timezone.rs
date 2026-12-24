//! 本机动态时区探测（仅 Windows 平台支持读取 Windows 时区键名）。
//!
//! 设计原理（Why）：`ironrdp_pdu::rdp::client_info::DynamicTimeZone` 要求传入 Windows
//! 注册表时区键名（如 `China Standard Time`、`Eastern Standard Time`），而非 IANA 名称；
//! 因此在 Windows 上直接调用 `GetDynamicTimeZoneInformation` 获取准确键名，其他平台
//! 保持 `None`，避免引入庞大且易过期的 IANA -> Windows 映射表。

use ironrdp_pdu::rdp::client_info::DynamicTimeZone;

/// 读取当前宿主系统的 Windows 动态时区配置；非 Windows 平台或读取失败时返回 `None`。
#[cfg(windows)]
pub(crate) fn local_dynamic_time_zone() -> Option<DynamicTimeZone> {
    use windows::Win32::System::Time::{
        DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation, TIME_ZONE_ID_INVALID,
    };

    let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
    // SAFETY: `info` 为栈上已清零的合法结构体指针，仅在当前调用期间写入。
    let result = unsafe { GetDynamicTimeZoneInformation(&mut info) };
    if result == TIME_ZONE_ID_INVALID {
        log::debug!("读取 Windows 动态时区信息失败，将跳过 dynamic_time_zone 通告");
        return None;
    }

    let len = info
        .TimeZoneKeyName
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(info.TimeZoneKeyName.len());
    if len == 0 {
        return None;
    }

    let key_name = String::from_utf16_lossy(&info.TimeZoneKeyName[..len]);
    Some(DynamicTimeZone {
        key_name,
        daylight_time_disabled: info.DynamicDaylightTimeDisabled != 0,
    })
}

/// 非 Windows 平台暂不维护 IANA -> Windows 时区键名映射表，直接返回 `None`。
#[cfg(not(windows))]
pub(crate) fn local_dynamic_time_zone() -> Option<DynamicTimeZone> {
    None
}
