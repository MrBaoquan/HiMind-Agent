import type { ManagedEvent, ManagedLivePreview, ManagedPreview } from '../services/managedSessions';

export type LivePreviewState = Pick<ManagedLivePreview, 'id' | 'size' | 'tail_start'> & { value: ManagedPreview };

export function applyLivePreview(previous: LivePreviewState | null, update: ManagedLivePreview | null): LivePreviewState | null {
  if (!update) return null;
  if (update.preview) return { id: update.id, size: update.size, tail_start: update.tail_start, value: update.preview };
  if (!previous || update.id !== previous.id || update.delta === null
    || update.tail_start < previous.tail_start || update.tail_start > previous.size || update.size < previous.size) return null;
  const { value } = previous;
  const trim = update.tail_start - previous.tail_start;
  const tail = value.continuation ?? value.content;
  const retained = trim ? new TextDecoder().decode(new TextEncoder().encode(tail).subarray(trim)) : tail;
  return { id: update.id, size: update.size, tail_start: update.tail_start,
    value: value.continuation == null ? { ...value, content: retained + update.delta } : { ...value, continuation: retained + update.delta } };
}

export function mergeManagedEvents(current: ManagedEvent[], incoming: ManagedEvent[]): ManagedEvent[] {
  const bySequence = new Map(current.map(item => [item.sequence, item]));
  for (const item of incoming) {
    const old = bySequence.get(item.sequence);
    if (old && (old.session_id !== item.session_id || old.event.provider_event_id !== item.event.provider_event_id)) throw new Error('SESSION_EVENT_SEQUENCE_CONFLICT');
    bySequence.set(item.sequence, item);
  }
  return [...bySequence.values()].sort((a, b) => a.sequence - b.sequence);
}

export const MAX_MANAGED_EVENT_WINDOW = 200;
export function boundedManagedEvents(current: ManagedEvent[], incoming: ManagedEvent[], edge: 'older' | 'newer') {
  const merged = mergeManagedEvents(current, incoming);
  return edge === 'older' ? merged.slice(0, MAX_MANAGED_EVENT_WINDOW) : merged.slice(-MAX_MANAGED_EVENT_WINDOW);
}

export async function submittedProviderRequest(session: string, request: string): Promise<string> {
  // See session_service/requests.rs: receipt. Routed executor segments may use a different session ID.
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(session + ':' + request));
  return 'himind-' + Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, '0')).join('');
}

export function managedSubmittedMessageEvent(
  submission: { session: string; after: number; providerRequest?: string; turn?: string | null },
  events: readonly ManagedEvent[],
) {
  return events.find(({ session_id, sequence, event }) => {
    if (session_id !== submission.session || sequence <= submission.after || event.event_type !== 'message.user') return false;
    if (submission.providerRequest && event.payload.request_id) return event.payload.request_id === submission.providerRequest;
    return Boolean(submission.turn && event.turn_id === submission.turn);
  });
}

export function hasSubmittedMessageEvent(
  submission: Parameters<typeof managedSubmittedMessageEvent>[0], events: readonly ManagedEvent[],
) {
  return Boolean(managedSubmittedMessageEvent(submission, events));
}
export function managedConversation(events: ManagedEvent[]) {
  let activeTurn = '';
  let outcome = '';
  const messages: ManagedEvent[] = [];
  const entries: ManagedEvent[] = [];
  for (const record of events) {
    const event = record.event;
    if (event.event_type === 'turn.started') { activeTurn = event.turn_id || ''; outcome = ''; }
    else if (['turn.completed', 'turn.canceled', 'turn.failed'].includes(event.event_type)) {
      // A late completion from an old turn cannot end the current turn.
      if (!activeTurn || activeTurn === event.turn_id) { activeTurn = ''; outcome = event.event_type; }
    }
    if (['message.user', 'message.assistant'].includes(event.event_type)) {
      messages.push(record);
      entries.push(record);
    } else if (['tool.started', 'tool.completed', 'host.workflow_artifact', 'host.executor.switched', 'host.service.switched', 'context.compaction.completed'].includes(event.event_type)) {
      entries.push(record);
    }
  }
  return { messages, entries, activeTurn, outcome };
}

export function visibleManagedPreview(preview: ManagedPreview | null, activeTurn: string, entries: ManagedEvent[]) {
  if (!preview || !activeTurn || preview.turn_id !== activeTurn) return null;
  const settled = entries.some(({ event }) =>
    event.turn_id === activeTurn && event.event_type === 'message.assistant'
      && (event.provider_event_id === preview.settled_event_id
        || (preview.after_provider_sequence !== null && event.provider_sequence != null
          && event.provider_sequence > preview.after_provider_sequence))
  );
  return settled ? null : preview.content;
}

export function pairManagedActivities(entries: ManagedEvent[]) {
  // A tool identity is local to one session and one turn. Keep independent
  // records when either event lacks an identity or a completion has no start.
  const pairs = new Map<number, ManagedEvent>();
  const consumed = new Set<number>();
  const starts = new Map<string, ManagedEvent>();
  for (const row of entries) {
    const { event: { event_type, payload, turn_id } } = row;
    if (!turn_id || !payload.activity_id) continue;
    const key = JSON.stringify([row.session_id, row.event.runtime_provider, row.event.provider_session_id, turn_id, payload.activity_id]);
    if (event_type === 'tool.started') starts.set(key, row);
    if (event_type === 'tool.completed') {
      const start = starts.get(key);
      if (start) {
        starts.delete(key);
        pairs.set(start.sequence, row);
        consumed.add(row.sequence);
      }
    }
  }
  return { pairs, consumed };
}

export function managedError(reason: unknown): { message: string; detail: string } {
  const detail = String(reason).replace(/^Error:\s*/, '');
  const hints: Array<[string, string]> = [
    ['CODEX_REASONING_ROUTE_CHANGED', '服务线路已切换。请核对模型后再发送。'],
    ['SESSION_AI_SERVICE_CHANGED', '服务配置已更新。请重新选用服务，再重试未送达的消息。'],
    ['SESSION_AI_SERVICE_MODEL_UNAVAILABLE', '该模型已从服务目录移除。请选择另一个模型。'],
    ['SESSION_AI_SERVICE_UNAVAILABLE', '服务或凭据不可用。请在 AI 服务中检查后重试。'],
    ['SESSION_AI_SERVICE_PROTOCOL_UNSUPPORTED', '所选执行器不支持这个服务接口。请选择模型菜单中可用的服务。'],
    ['SESSION_AI_SERVICE_EXECUTOR_UNSUPPORTED', '当前执行器不支持会话级服务绑定。'],
    ['SESSION_AI_SERVICE_HANDOFF_FAILED', '服务交接未完成，原消息未送达。可以重新选用服务后重试。'],
    ['SESSION_AI_SERVICE_BINDING_CHANGED', '执行器服务绑定核对失败。请重新选用服务。'],
    ['CODEX_CREATE_PREFLIGHT_FAILED', 'Codex 连接准备失败，会话尚未提交。草稿已保留，可以重试。'],
    ['SESSION_SWITCH_DRAIN_QUEUE', '请先处理当前轮次、待发和待核对消息，再切换执行器。'],
    ['SESSION_QUEUED_EXECUTION_CHANGED', '执行器或权限已变化，消息未发送。'],
    ['SESSION_SKILL_REFERENCE_STALE', '技能版本或工作区启用状态已变化。请从草稿重选。'],
    ['CODEX_SKILL_REFERENCE_STALE', 'Codex 原生技能已变化。请从草稿重选。'],
    ['SESSION_SKILL_DEPENDENCY_BLOCKED', '技能所需依赖不可用。查看技能列表中的说明。'],
    ['SESSION_SKILL_DELIVERY_UNSUPPORTED', '当前执行器无法接收所选技能。请从草稿重选。'],
    ['SESSION_SKILL_GUIDANCE_TOO_LONG', '本轮技能指导和消息超过长度限制。'],
    ['SESSION_SWITCH_DELIVERY_PENDING', '交接或首条消息待核对。请先核对原请求。'],
    ['SESSION_SWITCH_SELECTION_CHANGED', '执行器选择已更新，请确认后再发送。'],
    ['SESSION_SWITCH_PREVIEW_EXPIRED', '切换预览已失效，请重新选择执行器。'],
    ['SESSION_SWITCH_SKILL_REVIEW_REQUIRED', '目标执行器无法接收所选技能。请核对草稿中的引用后再发送。'],
    ['SESSION_SWITCH_ATTACHMENTS_REQUIRE_RESELECT', '请先移除当前附件和引用，完成切换后重新添加。'],
    ['SESSION_SWITCH_CREATE_PENDING', '下一执行器尚未接纳消息。请核对切换状态，草稿已保留。'],
    ['SESSION_SWITCH_ACCESS_UNSUPPORTED', '目标执行器目前无法提供相同的访问权限。'],
    ['SESSION_SWITCH_HANDOFF_TOO_LONG', '交接记录和新消息合计超过长度上限。请缩短后重试。'],
    ['SESSION_SWITCH_HANDOFF_HISTORY_CHANGED', '会话历史已更新。请重新选择执行器并核对交接内容。'],
    ['SESSION_ORGANIZATION_BUSY', '请先完成当前轮次并处理待派发或待核对的消息。'],
    ['SESSION_DELIVERY_SUMMARY_INVALID', '交付摘要最多可填写 6000 字。'],
    ['session access migration', '会话存储升级失败，请更新 Agent 后重新读取。已有对话和草稿保留。'],
    ['SESSION_STEER_UNAVAILABLE', '当前连接尚未提供轮次追加，请保留草稿。'],
    ['SESSION_STEER_REJECTED', '当前轮次未接受追加，草稿已保留。'],
    ['SESSION_SIDE_CHAT_UNCERTAIN', '侧会话创建结果待核对，请使用原请求继续核对。'],
    ['SESSION_SIDE_CHAT_UNAVAILABLE', '当前会话无法创建侧会话。'],
    ['SESSION_SIDE_CHAT_RESULT_REQUIRED', '该回复尚未保存为已完成结果。'],
    ['SESSION_SIDE_CHAT_INVALID', '无法确认侧会话与来源会话的关系。'],
    ['SESSION_FORK_TURN_UNAVAILABLE', '此轮次暂不可用于创建分支。'],
    ['SESSION_REVERT_BUSY', '等当前轮次和待处理消息结束后再回滚。'],
    ['SESSION_REVERT_BOUNDARY_CHANGED', '对话历史已变化，请重新选择回滚位置。'],
    ['SESSION_REVERT_REJECTED', '执行器未应用对话回滚。'],
    ['SESSION_REVERT_OUTCOME_UNCERTAIN', '回滚结果待核对，可以使用原请求继续核对。'],
    ['SESSION_SIDE_CHAT_PREFLIGHT', '侧会话未创建。请核对来源会话和执行器连接后再试。'],
    ['DEEPSEEK_HARNESS_REQUEST_BUSY', '执行器正在处理另一项请求，请稍后重试。'],
    ['SESSION_WORKSPACE_MISMATCH', '会话目录不一致，请核对项目目录后重试。'],
    ['SESSION_TITLE_INVALID', '标题需在 120 字以内，不能包含换行或控制字符。'],
    ['SESSION_NOT_FOUND', '会话记录不存在，请重新读取对话列表。'],
    ['SESSION_EXPORT_HISTORY_UNAVAILABLE', '暂时无法读取用于导出的对话历史。'],
    ['SESSION_EXPORT_TOO_LARGE', '对话超过单次导出上限。'],
    ['SESSION_MESSAGE_HISTORY_CHANGED', '对话历史已更新，请刷新后重试。'],
    ['SESSION_DELETE_BUSY', '会话正在运行或等待处理。请在本轮结束后删除。'],
    ['__AUTH_REQUIRED', '执行器需要登录，请检查执行器或改用已注册的 AI 服务。'],
    ['ACP_PROMPT_NOT_SENT_RESUME', '执行器未恢复原会话，请稍后重试。'],
    ['ACP_PROMPT_NOT_SENT_SERVICE', '无法确认本轮 AI 服务，请检查模型连接。'],
    ['ACP_PROMPT_NOT_SENT_PERMISSIONS', '无法确认执行器的访问权限。'],
    ['ACP_PROMPT_NOT_SENT_MODEL', '无法确认所选模型，请检查模型连接。'],
    ['ACP_PROMPT_NOT_SENT_CONNECT', '执行器连接尚未就绪，请稍后重试。'],
    ['WORKBUDDY_AUTH_REQUIRED', '使用原生模型需登录 WorkBuddy Code CLI，也可从模型菜单选用已注册的 AI 服务。'],
    ['WORKBUDDY_PROFILE_UNAVAILABLE', '请先配置 WorkBuddy Code CLI。'],
    ['WORKBUDDY_NATIVE_MODE_UNCONFIRMED', '暂时无法确认 WorkBuddy Code 的访问模式。'],
    ['ANTIGRAVITY_AUTH_REQUIRED', 'Antigravity CLI 尚未登录，请在终端运行 agy acp --login 后重试。'],
    ['ANTIGRAVITY_RUNTIME_UNAVAILABLE', '未发现 Antigravity CLI。请安装 CLI 并确认 agy 可从 PATH 调用。'],
    ['ANTIGRAVITY_PROFILE_INVALID', 'Antigravity CLI 配置无效，请检查是否使用 agy acp。'],
    ['ANTIGRAVITY_DISABLED', 'Antigravity 执行器已停用，请在设置中启用配置。'],
    ['ANTIGRAVITY_EXECUTION_ACCESS_UNAVAILABLE', 'Antigravity 目前只支持明确选择完全访问的会话。'],
    ['ANTIGRAVITY_WORKSPACE_SANDBOX_UNAVAILABLE', 'Antigravity ACP 未提供工作区写入沙箱；当前只接受完全访问权限。'],
    ['SESSION_DELETED', '此对话已删除。恢复后可继续发送消息。'],
    ['SESSION_BUSY', '上一轮还在运行，完成或停止后再发送。'],
    ['SESSION_COMPACTION_BUSY', '等当前轮次或待处理消息结束后，再压缩上下文。'],
    ['SESSION_COMMAND_BUSY', '等当前轮次和待处理消息结束后，可运行执行器指令。'],
    ['SESSION_COMMAND_STALE', '执行器已更新这条指令，请重新选择。'],
    ['SESSION_COMMAND_CATALOG_UNAVAILABLE', '暂时无法读取执行器指令。'],
    ['SESSION_COMMAND_INVALID', '请核对指令名称和参数。'],
    ['SESSION_COMPACTION_NO_HISTORY', '发送一条消息并等它完成后，即可压缩上下文。'],
    ['OPENCODE_PROFILE_UNAVAILABLE', '所选 OpenCode 配置不可用，请到「设置 → 执行器」核对。'],
    ['SESSION_EXECUTOR_INSTANCE_INVALID', '执行器配置标识无效，请刷新配置后重新选择。'],
    ['SESSION_EXECUTOR_INSTANCE_UNSUPPORTED', '此执行器暂不支持所选配置实例，请重新选择。'],
    ['SESSION_EXECUTOR_INSTANCE_IMMUTABLE', '已有对话的执行器实例不能切换，请按所需配置新建对话。'],
    ['SESSION_EXECUTOR_BINDING_CONFLICT', '执行器配置或程序已变化，请核对原配置后重连，或新建对话。'],
    ['OPENCODE_RUNTIME_UNAVAILABLE', '无法启动 OpenCode，请检查本机安装。'],
    ['OPENCODE_NATIVE_EXECUTABLE_REQUIRED', 'OpenCode 需要原生可执行程序与 acp 启动参数，请检查执行器配置。'],
    ['OPENCODE_PROFILE_INVALID', 'OpenCode 配置无法读取，请在原客户端核对配置。'],
    ['OPENCODE_SESSION_ACCESS_UPDATE_UNSUPPORTED', '当前 OpenCode 版本无法原地更新权限。'],
    ['OPENCODE_SESSION_ACCESS_UPDATE_UNCONFIRMED', '权限更新待核对，请重新选择刚才的权限。'],
    ['OPENCODE_WORKSPACE_SANDBOX_UNAVAILABLE', 'OpenCode 未提供工作区写入沙箱，请新建只读或完全访问会话。'],
    ['OPENCODE_EXECUTION_ACCESS_INVALID', 'OpenCode 会话权限记录无效，请刷新核对；已有会话不会自动提权。'],
    ['OPENCODE_EXECUTION_ACCESS_UNAVAILABLE', 'OpenCode 不支持所选权限，请新建只读或完全访问会话。'],
    ['OPENCODE_WORKSPACE_WRITE_BUSY', '有其他任务正在修改此工作区，消息未发送。请稍后再试。'],
    ['OPENCODE_TURN_NOT_OWNED', '当前轮次已结束或连接已断开，请刷新会话。'],
    ['OPENCODE_TURN_RECOVERY_REQUIRED', '上一轮结果待核对，请先重新连接。'],
    ['OPENCODE_OWNER_BUSY', '上一轮还在运行，完成或停止后再发送。'],
    ['OPENCODE_NATIVE_MODE_', '无法确认 OpenCode 原生执行模式，请在原客户端核对会话后重新连接。'],
    ['DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE', '无法启动 DeepSeek Harness，请检查官方客户端是否已安装。'],
    ['DEEPSEEK_HARNESS_TURN_NOT_OWNED', '当前轮次已结束或连接已断开，请刷新会话。'],
    ['DEEPSEEK_HARNESS_TURN_RECOVERY_REQUIRED', '上一轮结果待核对，请先重新连接。'],
    ['DEEPSEEK_HARNESS_OWNER_BUSY', '上一轮还在运行，完成或停止后再发送。'],
    ['DEEPSEEK_HARNESS_EXECUTION_ACCESS_INVALID', 'Harness 会话权限记录无效，请刷新核对；已有会话不会自动提权。'],
    ['DEEPSEEK_HARNESS_EXECUTION_ACCESS_UNAVAILABLE', 'Harness 不支持所选权限，请核对权限模式后新建对话。'],
    ['DEEPSEEK_HARNESS_WORKSPACE_WRITE_BUSY', '有其他任务正在修改此工作区，消息未发送。请稍后再试。'],
    ['CODEX_AUTH_REQUIRED', '当前 Codex 模型来源需要网关授权。请在原客户端完成授权后重试。'],
    ['CODEX_WORKSPACE_WRITE_BUSY', '有其他任务正在修改此工作区，消息未发送。请稍后再试。'],
    ['CODEX_EXECUTION_ACCESS', '工具权限不可用，消息未发送。请检查本机沙箱。'],
    ['SESSION_EXECUTION_ACCESS_CONFLICT', '对话权限不一致，请核对原对话或新建。'],
    ['SESSION_EXECUTION_ACCESS_IMMUTABLE', '已有对话不能切换工具权限，请按所需权限新建对话。'],
    ['CODEX_IMAGE_INVALID', '无法使用这张图片。请选择 PNG 或 JPEG 图片，并确认文件尺寸和分辨率符合限制。'],
    ['CODEX_IMAGE_SELECTION_LIMIT', '待发送的图片已达本机上限，请先移除其他草稿中的图片。'],
    ['CODEX_IMAGE_INPUT_UNSUPPORTED', '所选模型不支持图片输入。'],
    ['CODEX_IMAGE_MESSAGE_TOO_LONG', '附带图片时，正文和批注最多 16000 字。请缩短内容或移除图片。'],
    ['CODEX_IMAGE_OUTSIDE_WORKSPACE', '图片必须位于当前项目工作区内。'],
    ['CODEX_IMAGE_PLATFORM_UNAVAILABLE', '当前平台暂不支持安全的图片文件选择。'],
    ['CODEX_IMAGE_SELECTION_EXPIRED', '图片选择已过期，请重新选择。'],
    ['CODEX_IMAGE_DRAFT_UNAVAILABLE', '暂时无法读取或保存图片草稿。'],
    ['CODEX_THREAD_UNAVAILABLE', 'Codex 无法继续此会话，消息未发送。请在原客户端检查会话及模型服务。'],
    ['GATEWAY', 'Codex 连接需要确认，请在原客户端完成连接后重试。'],
    ['SESSION_RUNTIME_NOT_RUNNING', '会话执行器未运行，可重新连接后继续。'],
    ['CODEX_CONTROL', 'Codex 连接已中断，可重新连接后继续。'],
    ['CLAUDE_RUNTIME_UNAVAILABLE', '无法启动 Claude Code，请检查本机安装。'],
    ['CLAUDE_EXECUTION_ACCESS_UNAVAILABLE', 'Claude Code 暂未提供工作区写入沙箱，请新建只读或完全访问会话。'],
    ['CLAUDE_EXECUTION_ACCESS_INVALID', 'Claude Code 会话权限无效，请刷新核对；已有会话不会自动提权。'],
    ['CLAUDE_FILE_GRANT_MODE_MISMATCH', '此会话使用原生工具权限，不能混用本轮指定文件授权。'],
    ['CLAUDE_TURN_NOT_OWNED', 'Claude Code 已结束或已失去当前轮次，请刷新会话状态。'],
    ['CLAUDE_TURN_RECOVERY_REQUIRED', 'Claude Code 上一轮结果待核对，请先重新连接。'],
    ['CLAUDE_FILE_SELECTION_EXPIRED', '本轮文件选择已过期，请重新选择。'],
    ['CLAUDE_FILE_OUTSIDE_WORKSPACE', '请选择当前会话目录内的普通文件。'],
    ['CLAUDE_FILE_SELECTION_INVALID', '一次可选择 1 到 8 个文件。'],
    ['CLAUDE_FILE_CONTENT_INVALID', '请选择不超过 16 KB 的 UTF-8 文本文件。'],
    ['CLAUDE_FILE_UNAVAILABLE', '选中的文件无法打开，请检查文件是否存在或被占用。'],
    ['CLAUDE_FILE_PLATFORM_UNAVAILABLE', '此系统尚不支持 Claude Code 文件授权。'],
    ['CLAUDE_FILE_TOOLS_UNAVAILABLE', '本轮文件工具未能打开，请重新选择后再试。'],
    ['CLAUDE_WORKSPACE_WRITE_BUSY', '有其他任务正在修改此工作区。可选择只读文件，或稍后再试。'],
    ['SESSION_TURN', '当前轮次已变化，请等待会话状态更新。'],
    ['OUTCOME_UNCERTAIN', '投递结果待核对，请先核对投递状态。'],
    ['PROJECT_WORKSPACE_MISMATCH', '目录归属已变化，请重新选择项目目录。'],
  ];
  return { message: hints.find(([code]) => detail.includes(code))?.[1] || '操作未完成，请重试或查看诊断详情。', detail };
}
