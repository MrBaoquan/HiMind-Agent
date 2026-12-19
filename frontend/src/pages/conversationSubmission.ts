/** One decision for the button, keyboard route and the assistive hint. */
export function submissionPolicy(s: {
  retired: boolean; question: 'approval' | 'question' | 'external' | null;
  uncertain: boolean; stopping: boolean; pending: boolean; working: boolean;
  paused: boolean; queue: boolean; steer: boolean; grant: boolean; context: boolean;
  empty: boolean; blocked: boolean;
}) {
  const enqueue = s.paused || s.working && s.queue;
  const action = s.paused ? '加入队尾' : enqueue ? '下一轮发送' : '发送';
  const hold = s.retired ? '此会话保留为历史记录'
    : s.question === 'approval' ? '请先处理审批，草稿不会发送'
    : s.question === 'question' ? '请先回答上面的问题，草稿不会发送'
    : s.question ? '请在原客户端处理，草稿已保留'
    : s.uncertain ? '上一条还在核对，草稿已保留'
    : s.stopping ? '正在停止，草稿已保留'
    : s.pending ? '正在确认发送状态，草稿已保留'
    : (s.working || s.paused) && s.grant ? '文件授权需在队列结束后单独提交'
    : '';
  const canSteer = s.working && s.steer && !s.paused && !hold;
  const steerHint = canSteer && s.context ? '附件和引用无法补充本轮' : '';
  const wait = s.working && !enqueue;
  const hint = hold || (wait ? '本轮结束后可发送' : 'Enter ' + action) +
    (canSteer ? ' · ' + (steerHint || 'Ctrl+Enter 补充本轮') : '');
  return {
    action, enqueue, hold, canSteer, steerHint, hint,
    placeholder: hold || (s.working || s.paused ? hint : '输入消息…'),
    disabled: Boolean(hold || wait || s.empty || s.blocked),
    steerDisabled: !canSteer || s.context || s.empty || s.blocked,
  };
}
