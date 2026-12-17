//! AI 运行阶段的强类型契约模型。
//!
//! 设计原理（Why）：运行阶段需要同时在控制器、内置 Agent、ACP 子进程与界面之间
//! 传播，若直接传递中文字符串，调用方会各自拼装提示语，既无法可靠比较阶段，
//! 也无法让界面按阶段选择慢响应提示。用带载荷的枚举表达所有合法阶段，界面层
//! 再按当前语言统一渲染文案。

/// 当前 AI 运行所处阶段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiRunStage {
    /// 正在准备对话上下文与输入消息。
    PreparingContext,
    /// 正在启动外部 ACP Agent 子进程。
    StartingAcpAgent,
    /// 正在恢复既有外部 ACP 会话。
    RestoringAcpSession,
    /// 正在等待模型响应或下一个模型轮次。
    WaitingModel,
    /// 正在接收并展示推理/思考内容。
    Thinking,
    /// 正在接收并展示正式回复内容。
    GeneratingReply,
    /// 正在执行具体工具。
    ExecutingTool { summary: String },
    /// 正在等待用户审批。
    AwaitingApproval { summary: String },
    /// 已请求停止，正在等待运行收尾。
    Stopping,
    /// 其它阶段提示（例如计划焦点、Hook 提示、上下文压缩或回滚）。
    Notice { text: String },
}
