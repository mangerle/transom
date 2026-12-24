//! RDP 服务端重定向（含 RDSTLS 加密凭据）解析与连接器参数应用。
//!
//! 设计原理（Why）：GNOME Remote Desktop（Remote Login）与 Windows 会话代理会通过
//! `ServerRedirectionPdu` 要求客户端重连到目标会话节点。将重定向报文解析独立为
//! 纯函数模块，既避免 `connector.rs` 超出单文件行数上限，也便于单元测试覆盖异常载荷。

use crate::error::RdpError;
use ironrdp_connector::ClientConnector;
use ironrdp_pdu::gcc::{ClientClusterData, RedirectionFlags, RedirectionVersion};
use ironrdp_pdu::rdp::server_redirection::{
    ServerRedirectionFlags, ServerRedirectionPdu, redirection_text,
};

/// 最多允许连续跟随的服务端重定向跳数，防止异常服务端诱导死循环重连。
pub(crate) const MAX_REDIRECTIONS: usize = 3;

/// 从 `ServerRedirectionPdu` 提取出的下一次重连上下文。
pub(crate) struct RedirectTarget {
    pub(crate) host: String,
    pub(crate) session_id: u32,
    pub(crate) load_balance_info: Option<String>,
    pub(crate) username: Option<String>,
    pub(crate) domain: Option<String>,
    pub(crate) password_cookie: Option<Vec<u8>>,
    pub(crate) rdstls_guid: Option<Vec<u8>>,
}

impl RedirectTarget {
    /// 解析服务端重定向报文；未携带可用目标地址时返回协议错误。
    ///
    /// # Errors
    /// 目标地址缺失或 UTF-16 字符串非法时返回 [`RdpError::Protocol`]。
    pub(crate) fn from_pdu(pdu: &ServerRedirectionPdu) -> Result<Self, RdpError> {
        let host = decode_optional_text(pdu.target_fqdn.as_ref())
            .or_else(|| decode_optional_text(pdu.target_net_address.as_ref()))
            .or_else(|| decode_optional_text(pdu.target_netbios_name.as_ref()))
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| RdpError::Protocol {
                stage: "服务端重定向解析",
                detail: format!("重定向至会话 {} 未提供有效目标地址", pdu.session_id),
            })?;

        let load_balance_info = pdu
            .load_balance_info
            .as_ref()
            .and_then(|bytes| String::from_utf8(bytes.clone()).ok())
            .filter(|text| !text.is_empty());

        let is_pk_encrypted = pdu
            .flags
            .contains(ServerRedirectionFlags::PASSWORD_IS_PK_ENCRYPTED);
        let rdstls_guid = is_pk_encrypted
            .then(|| pdu.redirection_guid.clone())
            .flatten()
            .filter(|guid| !guid.is_empty());

        Ok(Self {
            host,
            session_id: pdu.session_id,
            load_balance_info,
            username: decode_optional_text(pdu.username.as_ref()),
            domain: decode_optional_text(pdu.domain.as_ref()),
            password_cookie: pdu.password.clone().filter(|bytes| !bytes.is_empty()),
            rdstls_guid,
        })
    }

    /// 将重定向会话 ID、负载均衡令牌与 RDSTLS/Cookie 凭据挂载到新的连接器上。
    pub(crate) fn apply_to_connector(self, mut connector: ClientConnector) -> ClientConnector {
        connector = connector.with_cluster_data(ClientClusterData {
            flags: RedirectionFlags::REDIRECTION_SUPPORTED
                | RedirectionFlags::REDIRECTED_SESSION_FIELD_VALID,
            redirection_version: RedirectionVersion::V6,
            redirected_session_id: self.session_id,
        });

        if let Some(lb_info) = self.load_balance_info {
            connector = connector.with_load_balance_info(lb_info);
        }

        match (self.rdstls_guid, self.password_cookie) {
            (Some(guid), Some(password)) => {
                connector = connector.with_rdstls_redirection(guid, password);
            }
            (None, Some(cookie)) => {
                connector = connector.with_redirection_password_cookie(cookie);
            }
            _ => {}
        }

        connector
    }
}

fn decode_optional_text(
    value: Option<&ironrdp_pdu::rdp::server_redirection::CbU32StringNullIncluded>,
) -> Option<String> {
    value
        .and_then(|raw| redirection_text(raw).ok())
        .map(|text| text.trim_end_matches('\0').to_string())
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_pdu::rdp::server_redirection::CbU32StringNullIncluded;

    fn utf16_null(text: &str) -> CbU32StringNullIncluded {
        let mut bytes = Vec::with_capacity((text.len() + 1) * 2);
        for unit in text.encode_utf16().chain(std::iter::once(0)) {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        CbU32StringNullIncluded::from_utf16le_bytes(&bytes).expect("合法 UTF-16LE 字符串")
    }

    #[test]
    fn from_pdu_extracts_rdstls_target_and_rejects_missing_host() {
        let pdu = ServerRedirectionPdu {
            session_id: 42,
            flags: ServerRedirectionFlags::TARGET_FQDN
                | ServerRedirectionFlags::PASSWORD_IS_PK_ENCRYPTED
                | ServerRedirectionFlags::REDIRECTION_GUID,
            target_net_address: None,
            load_balance_info: Some(b"Cookie: mstshash=test\r\n".to_vec()),
            username: Some(utf16_null("alice")),
            domain: Some(utf16_null("CORP")),
            password: Some(vec![1, 2, 3]),
            target_fqdn: Some(utf16_null("rdp-node-2.internal")),
            target_netbios_name: None,
            tsv_url: None,
            redirection_guid: Some(vec![9, 8, 7]),
            target_certificate: None,
            target_net_addresses: None,
        };
        let target = RedirectTarget::from_pdu(&pdu).expect("应成功解析 RDSTLS 重定向目标");
        assert_eq!(target.host, "rdp-node-2.internal");
        assert_eq!(target.session_id, 42);
        assert_eq!(target.username.as_deref(), Some("alice"));
        assert_eq!(target.domain.as_deref(), Some("CORP"));
        assert_eq!(target.rdstls_guid.as_deref(), Some(&[9, 8, 7][..]));
        assert_eq!(target.password_cookie.as_deref(), Some(&[1, 2, 3][..]));

        let empty = ServerRedirectionPdu {
            session_id: 7,
            flags: ServerRedirectionFlags::empty(),
            target_net_address: None,
            load_balance_info: None,
            username: None,
            domain: None,
            password: None,
            target_fqdn: None,
            target_netbios_name: None,
            tsv_url: None,
            redirection_guid: None,
            target_certificate: None,
            target_net_addresses: None,
        };
        assert!(matches!(
            RedirectTarget::from_pdu(&empty),
            Err(RdpError::Protocol { .. })
        ));
    }
}
