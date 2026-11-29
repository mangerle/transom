//! 会话表单操作与钥匙串凭据读写。

use crate::app::app_settings;
use crate::app::{AppShell, AppState};
use crate::palette::localized_error;
use crate::session_form::SessionFormView;
use gpui_kit::*;
use transom_core::{
    AppError, Connection, ErrorCode, SecretKey, SecretKind, SecretOwner, SecretStore, Session,
    SessionId,
};
use zeroize::Zeroizing;

impl AppState {
    pub(crate) fn identity_options(&self) -> Vec<crate::session_form::IdentityOption> {
        self.session
            .catalog
            .identities
            .iter()
            .map(|identity| crate::session_form::IdentityOption {
                id: identity.id,
                name: identity.name.clone(),
                username: identity.username.clone(),
                auth: identity.auth.clone(),
            })
            .collect()
    }

    /// 目录里的跳板机候选：只列 SSH 会话，并排除会形成环的候选。
    pub(crate) fn jump_options(
        &self,
        exclude: Option<SessionId>,
    ) -> Vec<crate::session_form::JumpOption> {
        let mut options = Vec::with_capacity(self.session.catalog.sessions.len());
        for session in &self.session.catalog.sessions {
            if Some(session.id) == exclude {
                continue;
            }
            let Connection::Ssh(ssh) = &session.connection else {
                continue;
            };
            if let Some(excluded) = exclude
                && self.proxy_chain_reaches(session, excluded)
            {
                continue;
            }
            options.push(crate::session_form::JumpOption {
                id: session.id,
                name: session.name.clone(),
                host: ssh.host.clone(),
                port: ssh.port,
                jump_session_id: ssh.proxy_jump.as_ref().map(|jump| jump.jump_session_id),
            });
        }
        options
    }

    /// 候选会话的跳板链是否会回到 `target`（用于表单阶段的成环预防）。
    fn proxy_chain_reaches(&self, session: &Session, target: SessionId) -> bool {
        let Connection::Ssh(ssh) = &session.connection else {
            return false;
        };
        let mut visited = std::collections::HashSet::with_capacity(4);
        let mut cursor = ssh.proxy_jump.as_ref().map(|jump| jump.jump_session_id);
        while let Some(id) = cursor {
            if id == target {
                return true;
            }
            if !visited.insert(id) {
                return false;
            }
            let Some(next) = self
                .session
                .catalog
                .sessions
                .iter()
                .find(|candidate| candidate.id == id)
            else {
                return false;
            };
            let Connection::Ssh(next_ssh) = &next.connection else {
                return false;
            };
            cursor = next_ssh
                .proxy_jump
                .as_ref()
                .map(|jump| jump.jump_session_id);
        }
        false
    }

    /// 获取目录中所有已存在的文件夹路径清单（排重且字典序）。
    pub(crate) fn folder_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self
            .session
            .catalog
            .folders
            .iter()
            .filter_map(|folder| self.session.catalog.folder_path(folder.id))
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }
}

impl AppShell {
    /// 在会话表单中选择指定分组，并自动应用该分组及其祖先的默认继承属性。
    pub(crate) fn select_form_folder(
        &mut self,
        folder_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let defaults = self
            .state
            .session
            .catalog
            .folders
            .iter()
            .find(|folder| {
                self.state.session.catalog.folder_path(folder.id).as_deref() == Some(folder_path)
            })
            .map(|folder| {
                self.state
                    .session
                    .catalog
                    .inherited_folder_defaults(folder.id)
            })
            .unwrap_or_default();
        let view = self.state.ui.modals.session.form.clone();
        view.update(cx, |view, cx| {
            view.apply_folder_selection(folder_path, &defaults, window, cx);
        });
        cx.notify();
    }

    pub(crate) fn open_new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let init = crate::session_form::SessionFormInit {
            base: None,
            folder_path: None,
            identities: self.state.identity_options(),
            jump_options: self.state.jump_options(None),
            folder_options: self.state.folder_paths(),
            global_proxy: app_settings(cx).proxy.clone(),
            block_view: transom_core::BlockViewOverride::FollowGlobal,
        };
        let view = self.state.ui.modals.session.form.clone();
        view.update(cx, |view, cx| view.open(init, window, cx));
        cx.notify();
    }

    pub(crate) fn open_edit_session(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self
            .state
            .session
            .catalog
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .cloned()
        else {
            return;
        };
        let folder_path = session
            .folder_id
            .and_then(|id| self.state.session.catalog.folder_path(id));
        let is_serial = matches!(session.connection, Connection::Serial(_));
        let block_override = session.block_view;
        let init = crate::session_form::SessionFormInit {
            base: Some(session),
            folder_path,
            identities: self.state.identity_options(),
            jump_options: self.state.jump_options(Some(session_id)),
            folder_options: self.state.folder_paths(),
            global_proxy: app_settings(cx).proxy.clone(),
            block_view: block_override,
        };
        let view = self.state.ui.modals.session.form.clone();
        view.update(cx, |view, cx| view.open(init, window, cx));
        self.prefill_secrets(&view, window, cx);
        if is_serial {
            self.refresh_serial_ports(window, cx);
        }
    }

    /// 重新枚举系统串口并写回当前会话表单。
    fn refresh_serial_ports(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = self.state.runtime.services.serial_ports.list();
        let view = self.state.ui.modals.session.form.clone();
        view.update(cx, |view, cx| view.apply_serial_ports(result, window, cx));
        cx.notify();
    }

    /// 把编辑中会话已保存在钥匙串里的凭据填回表单输入框。
    fn prefill_secrets(
        &mut self,
        view: &Entity<SessionFormView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (session_id, fields) = {
            let view = view.read(cx);
            let Some(form) = view.state() else {
                return;
            };
            let Some(base) = form.base.as_ref() else {
                return;
            };
            let mut fields = Vec::new();
            if form.save_password {
                fields.push((SecretKind::Password, form.password.clone()));
            }
            if form.save_passphrase {
                fields.push((SecretKind::KeyPassphrase, form.passphrase.clone()));
            }
            (base.id, fields)
        };
        if fields.is_empty() {
            return;
        }
        crate::app::prefill_secret_fields(
            session_id.into(),
            fields,
            self.state.runtime.services.secret_store.clone(),
            window,
            cx,
        );
    }

    /// 消费会话表单实体上交的保存与删除意图。
    ///
    /// 事件自带构建结果与会话 ID，这里禁止回读实体，避免实体 emit 期间
    /// 形成双重租借。
    pub(crate) fn on_session_form_event(
        &mut self,
        event: &crate::session_form::SessionFormEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            crate::session_form::SessionFormEvent::Save {
                built,
                save_password,
                save_passphrase,
            } => self.apply_session_form_save(built, *save_password, *save_passphrase, cx),
            crate::session_form::SessionFormEvent::SaveBatch {
                items,
                save_password,
                save_passphrase,
            } => self.apply_session_form_save_batch(items, *save_password, *save_passphrase, cx),
            crate::session_form::SessionFormEvent::ImportExternal { kind } => {
                crate::connection::import_external_sessions(&mut self.state, *kind, cx);
            }
            crate::session_form::SessionFormEvent::Delete { session_id } => {
                self.delete_session_by_id(*session_id, cx);
            }
            crate::session_form::SessionFormEvent::SelectFolder { path } => {
                self.select_form_folder(path, window, cx);
                let view = self.state.ui.modals.session.form.clone();
                view.update(cx, |view, cx| view.set_folder_open(false, cx));
            }
            crate::session_form::SessionFormEvent::RefreshSerialPorts => {
                self.refresh_serial_ports(window, cx);
            }
            crate::session_form::SessionFormEvent::SaveIdentity { built } => {
                self.apply_session_form_save_identity(built, cx);
            }
            crate::session_form::SessionFormEvent::PrefillIdentitySecrets { id, fields } => {
                crate::app::prefill_secret_fields(
                    SecretOwner::Identity(*id),
                    fields.clone(),
                    self.state.runtime.services.secret_store.clone(),
                    window,
                    cx,
                );
            }
        }
    }

    /// 保存会话表单内联新建或编辑的账户模板，落盘并后台写入钥匙串。
    fn apply_session_form_save_identity(
        &mut self,
        built: &crate::identity::BuiltIdentity,
        cx: &mut Context<Self>,
    ) {
        let identity = built.identity.clone();
        let identity_id = identity.id;
        if let Some(existing) = self
            .state
            .session
            .catalog
            .identities
            .iter_mut()
            .find(|item| item.id == identity_id)
        {
            *existing = identity;
        } else {
            self.state.session.catalog.identities.push(identity);
        }
        self.state.persist_catalog();

        let secret_writes: Vec<SecretWrite> = built
            .writes
            .iter()
            .map(|(key, value)| match value {
                Some(secret) => SecretWrite::Set(key.clone(), Zeroizing::new(secret.clone())),
                None => SecretWrite::Delete(key.clone()),
            })
            .collect();
        self.spawn_secret_writes(secret_writes, cx);
        cx.notify();
    }

    /// 后台顺序执行钥匙串写操作，失败时写回全局错误提示。
    fn spawn_secret_writes(&self, secret_writes: Vec<SecretWrite>, cx: &mut Context<Self>) {
        if secret_writes.is_empty() {
            return;
        }
        let secret_store = self.state.runtime.services.secret_store.clone();
        cx.spawn(async move |this, cx| {
            let error = cx
                .background_executor()
                .spawn(async move { apply_secret_writes(secret_store.as_ref(), &secret_writes) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(error) = error {
                    this.state.set_error(localized_error(&error));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 保存会话表单：只做目录落盘与凭据写入，不发起连接。
    fn apply_session_form_save(
        &mut self,
        built: &crate::session_form::BuiltSession,
        save_password: bool,
        save_passphrase: bool,
        cx: &mut Context<Self>,
    ) {
        let editing = self
            .state
            .session
            .catalog
            .sessions
            .iter()
            .any(|session| session.id == built.session.id);
        let folder_count_before = self.state.session.catalog.folders.len();
        let mut built = built.clone();
        built.session.folder_id = built
            .folder_path
            .as_deref()
            .and_then(|path| self.state.session.catalog.ensure_folder_path(path));
        let folder_created = self.state.session.catalog.folders.len() != folder_count_before;
        let password_key = SecretKey::new(built.session.id, SecretKind::Password);
        let passphrase_key = SecretKey::new(built.session.id, SecretKind::KeyPassphrase);

        let mut secret_writes = Vec::new();
        if built.session.identity_id.is_none() {
            let preserve_existing_password =
                editing && !matches!(built.session.connection, Connection::Ssh(_));
            if save_password {
                match &built.password {
                    Some(password) => {
                        secret_writes.push(SecretWrite::Set(password_key, password.clone()))
                    }
                    None if !preserve_existing_password => {
                        secret_writes.push(SecretWrite::Delete(password_key))
                    }
                    None => {}
                }
            } else if !preserve_existing_password {
                secret_writes.push(SecretWrite::Delete(password_key));
            }
            if save_passphrase {
                match &built.key_passphrase {
                    Some(passphrase) => {
                        secret_writes.push(SecretWrite::Set(passphrase_key, passphrase.clone()))
                    }
                    None => secret_writes.push(SecretWrite::Delete(passphrase_key)),
                }
            } else {
                secret_writes.push(SecretWrite::Delete(passphrase_key));
            }
        }
        self.spawn_secret_writes(secret_writes, cx);

        let session_id = built.session.id;
        if editing {
            if let Some(existing) = self
                .state
                .session
                .catalog
                .sessions
                .iter_mut()
                .find(|session| session.id == session_id)
            {
                *existing = built.session;
            }
        } else {
            self.state.session.catalog.sessions.push(built.session);
        }
        if folder_created {
            self.state.persist_catalog();
        } else {
            self.state.persist_session_upsert(session_id);
        }
        cx.notify();
    }

    /// 批量保存新建的 SSH 会话清单：统一写入目录与钥匙串，不发起连接。
    fn apply_session_form_save_batch(
        &mut self,
        items: &[crate::session_form::BuiltSession],
        save_password: bool,
        save_passphrase: bool,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        let mut secret_writes = Vec::new();
        let mut added_count = 0usize;

        for item in items {
            let mut built = item.clone();
            built.session.folder_id = built
                .folder_path
                .as_deref()
                .and_then(|path| self.state.session.catalog.ensure_folder_path(path));
            if built.session.identity_id.is_none() {
                let password_key = SecretKey::new(built.session.id, SecretKind::Password);
                let passphrase_key = SecretKey::new(built.session.id, SecretKind::KeyPassphrase);
                if save_password && let Some(password) = &built.password {
                    secret_writes.push(SecretWrite::Set(password_key, password.clone()));
                }
                if save_passphrase && let Some(passphrase) = &built.key_passphrase {
                    secret_writes.push(SecretWrite::Set(passphrase_key, passphrase.clone()));
                }
            }
            self.state.session.catalog.sessions.push(built.session);
            added_count += 1;
        }

        self.spawn_secret_writes(secret_writes, cx);

        if self.state.persist_catalog() {
            self.state.ui.status =
                Some(rust_i18n::t!("form.batch_create_success", count = added_count).to_string());
        }
        cx.notify();
    }
}

/// 会话表单保存时需要执行的钥匙串写操作。
enum SecretWrite {
    Set(SecretKey, Zeroizing<String>),
    Delete(SecretKey),
}

/// 顺序执行钥匙串写操作，返回最后一个错误。
fn apply_secret_writes(secret_store: &dyn SecretStore, writes: &[SecretWrite]) -> Option<AppError> {
    let mut last_error = None;
    for write in writes {
        let result = match write {
            SecretWrite::Set(key, value) => secret_store.set(key, value.as_str()),
            SecretWrite::Delete(key) => match secret_store.delete(key) {
                Err(error) if error.code == ErrorCode::SecretStoreUnavailable => Ok(()),
                other => other,
            },
        };
        if let Err(error) = result {
            last_error = Some(error);
        }
    }
    last_error
}
