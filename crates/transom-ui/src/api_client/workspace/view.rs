//! API 项目工作区根布局：接口树、请求编辑器和响应面板。

use super::request_view::render_request_editor;
use super::response_view::render_response;
use super::tree_view::render_tree;
use super::types::{ApiWorkspaceEditors, ExecutionState, WorkspaceSplits, WorkspaceUiState};
use super::{ApiSidebarState, ApiSidebarView, ApiWorkspace};
use crate::api_client::modals::{
    config::render_config_modal, new_request::render_new_request_modal,
};
use crate::divider::v_resizable;
use crate::palette::Palette;
use crate::theme::tokens::rem_px;
use gpui_kit::base::v_flex;
use gpui_kit::component::resizable::resizable_panel;
use gpui_kit::*;
use transom_ui_icons::{AppIcon, CustomIcon};
use transom_api::{ApiEnvironmentId, ApiMethod, ApiProject, ApiProtocol, ApiRequest, ApiRequestId};

/// API 工作区渲染参数；所有跨实体数据由外壳在本帧读取后传入。
pub(crate) struct ApiWorkspaceParams<'a> {
    pub(crate) view: &'a Entity<ApiWorkspace>,
    pub(crate) api_sidebar: &'a Entity<ApiSidebarView>,
    pub(in crate::app::api_client) api_sidebar_state: &'a ApiSidebarState,
    pub(crate) project: &'a ApiProject,
    pub(crate) request: Option<&'a ApiRequest>,
    pub(crate) selected_request: Option<ApiRequestId>,
    pub(in crate::app::api_client) ui: &'a WorkspaceUiState,
    pub(in crate::app::api_client) exec: &'a ExecutionState,
    pub(in crate::app::api_client) editors: &'a ApiWorkspaceEditors,
    pub(in crate::app::api_client) splits: &'a WorkspaceSplits,
    pub(crate) rem: Pixels,
}

impl ApiWorkspaceParams<'_> {
    /// 当前选中请求的 HTTP 方法；未选中时默认为 GET。
    pub(in crate::app::api_client) fn method(&self) -> ApiMethod {
        self.request
            .map_or(ApiMethod::Get, |request| request.method)
    }

    /// 当前选中请求的协议；未选中时默认为 HTTP。
    pub(in crate::app::api_client) fn protocol(&self) -> ApiProtocol {
        self.request
            .map_or(ApiProtocol::Http, |request| request.protocol)
    }

    /// 当前激活环境 ID。
    pub(in crate::app::api_client) fn environment_id(&self) -> Option<ApiEnvironmentId> {
        self.project
            .active_environment_id
            .or_else(|| self.project.environments.first().map(|env| env.id))
    }
}

impl ApiWorkspace {
    /// 组装本帧渲染所需的只读参数对象，避免外层窗格逐字段解构拷贝。
    pub(crate) fn render_params<'a>(
        &'a self,
        view: &'a Entity<Self>,
        api_sidebar: &'a Entity<ApiSidebarView>,
        api_sidebar_state: &'a ApiSidebarState,
        rem: Pixels,
    ) -> ApiWorkspaceParams<'a> {
        ApiWorkspaceParams {
            view,
            api_sidebar,
            api_sidebar_state,
            project: &self.project,
            request: self.selected_request(),
            selected_request: self.selected_request,
            ui: &self.ui,
            exec: &self.exec,
            editors: &self.editors,
            splits: &self.splits,
            rem,
        }
    }
}

/// 渲染 API 项目工作区（仅包含请求编辑区与响应区，目录树统一在全局左侧槽位中渲染）。
pub(crate) fn render_api_workspace(params: ApiWorkspaceParams<'_>, p: &Palette) -> AnyElement {
    let editor = render_request_editor(&params, p);
    let response = render_response(&params, p);
    let editor_and_response = v_resizable("api-request-response-split")
        .with_state(&params.splits.request_response)
        .child(
            resizable_panel()
                .size(rem_px(28.0, params.rem))
                .child(editor),
        )
        .child(resizable_panel().child(response));

    v_flex()
        .relative()
        .size_full()
        .min_h_0()
        .overflow_hidden()
        .bg(p.background)
        .child(editor_and_response)
        .into_any_element()
}

/// 供全局左侧槽位渲染当前激活 API 工作区的项目目录树。
pub(crate) fn render_api_sidebar_panel(
    workspace: Option<&Entity<ApiWorkspace>>,
    api_sidebar: &Entity<ApiSidebarView>,
    window: &Window,
    cx: &App,
    p: &Palette,
) -> AnyElement {
    let Some(ws) = workspace else {
        return v_flex()
            .size_full()
            .bg(p.background)
            .justify_center()
            .items_center()
            .child(crate::widgets::empty_state(
                AppIcon::Custom(CustomIcon::API),
                rust_i18n::t!("api.no_project_title").to_string(),
                rust_i18n::t!("api.no_project_hint").to_string(),
                p,
            ))
            .into_any_element();
    };
    let sidebar_state = api_sidebar.read(cx);
    let state = ws.read(cx);
    let params = state.render_params(ws, api_sidebar, &sidebar_state.state, window.rem_size());
    render_tree(&params, p)
}

/// 供 `dialog_host` 渲染当前激活 API 工作区的环境与全局配置弹窗内容。
pub(crate) fn render_api_config_dialog_body(
    workspace: &Entity<ApiWorkspace>,
    api_sidebar: &Entity<ApiSidebarView>,
    window: &Window,
    cx: &App,
    p: &Palette,
) -> AnyElement {
    let sidebar_state = api_sidebar.read(cx);
    let state = workspace.read(cx);
    let Some(section) = state.ui.config_modal else {
        return div().into_any_element();
    };
    let params = state.render_params(
        workspace,
        api_sidebar,
        &sidebar_state.state,
        window.rem_size(),
    );
    render_config_modal(&params, section, p)
}

/// 供 `dialog_host` 渲染当前激活 API 工作区的新建/导入请求弹窗内容。
pub(crate) fn render_api_new_request_dialog_body(
    workspace: &Entity<ApiWorkspace>,
    api_sidebar: &Entity<ApiSidebarView>,
    window: &Window,
    cx: &App,
    p: &Palette,
) -> AnyElement {
    let sidebar_state = api_sidebar.read(cx);
    let state = workspace.read(cx);
    let params = state.render_params(
        workspace,
        api_sidebar,
        &sidebar_state.state,
        window.rem_size(),
    );
    render_new_request_modal(&params, p)
}
