import { useRef, useState } from 'react';
import { MessageCircleQuestion, ShieldAlert } from 'lucide-react';
import { managedSessions, type ManagedQuestionRequest } from '../services/managedSessions';
import './ConversationQuestions.css';

export function ConversationQuestions({ sessionId, provider, request, disabled, onSettled }: {
  sessionId: string;
  provider?: string;
  request: ManagedQuestionRequest;
  disabled: boolean;
  onSettled: () => void;
}) {
  const [answers, setAnswers] = useState<Record<string, string>>({});
  const [choices, setChoices] = useState<Record<string, string[]>>({});
  const [phase, setPhase] = useState<'ready' | 'sending' | 'sent' | 'expired' | 'unknown'>('ready');
  const sending = useRef(false);
  const submittedAnswers = Object.fromEntries(request.questions.map(question => [question.id,
    question.multiple ? [...choices[question.id] ?? [], answers[question.id]?.trim()].filter(Boolean).join(', ')
      : answers[question.id]?.trim() || '']));
  const canSubmit = request.questions.every(question => submittedAnswers[question.id]);
  const setAnswer = (id: string, value: string) => setAnswers(current => ({ ...current, [id]: value }));
  async function submit(decision?: 'accept' | 'decline') {
    if ((!decision && !canSubmit) || sending.current || disabled || phase !== 'ready') return;
    sending.current = true;
    setPhase('sending');
    try {
      if (decision) await managedSessions.decideApproval(sessionId, request, decision);
      else await managedSessions.answerQuestion(sessionId, request, submittedAnswers);
      setPhase('sent');
    } catch (error) {
      setPhase(String(error).includes('SESSION_INTERACTION_EXPIRED') ? 'expired' : 'unknown');
    } finally {
      sending.current = false;
      onSettled();
    }
  }
  if (request.approval) return <section className="conversation-questions" aria-label={request.approval.kind === 'mcp' ? 'MCP 工具审批' : '命令审批'} tabIndex={-1} data-native-request-id={request.id} data-native-turn-id={request.turn_id}>
    <header><ShieldAlert size={16} aria-hidden="true" /><strong>{request.approval.kind === 'mcp' ? 'Codex 请求调用 MCP 工具' : provider === 'Codex' || !provider ? 'Codex 请求执行命令' : `${provider} 请求审批`}</strong></header>
    <div className="conversation-question-list">
      {request.approval.cwd ? <small>工作目录 {request.approval.cwd}</small> : null}
      <pre>{request.approval.detail}</pre>
      {request.approval.reason ? <p>{request.approval.reason}</p> : null}
    </div>
    {phase === 'ready' || phase === 'sending' ? <footer>
      <button type="button" className="btn" disabled={disabled || phase === 'sending'} onClick={() => void submit('decline')}>拒绝</button>
      <button type="button" className="btn btn-primary" disabled={disabled || phase === 'sending'} onClick={() => void submit('accept')}>允许本次</button>
    </footer> : <p role="status">{phase === 'sent' ? '已提交决定' : phase === 'expired' ? '审批已结束' : '提交状态待确认'}</p>}
  </section>;
  return <section className="conversation-questions" aria-label="执行器追问" tabIndex={-1} data-native-request-id={request.id} data-native-turn-id={request.turn_id}>
    <header><MessageCircleQuestion size={16} aria-hidden="true" /><strong>执行器在等待回答</strong>{request.questions.length > 1 && <small aria-live="polite">
      已答 {Object.values(submittedAnswers).filter(Boolean).length} / {request.questions.length}</small>}</header>
    {phase === 'ready' || phase === 'sending' ? <>
      <div className="conversation-question-list">
        {request.questions.map(question => <fieldset key={question.id} disabled={disabled || phase === 'sending'}>
          <legend>{question.question}</legend>
          {question.options.map(option => <label className="conversation-question-choice" key={option.label}>
            <input type={question.multiple ? 'checkbox' : 'radio'} name={request.id + ':' + question.id}
              checked={question.multiple ? choices[question.id]?.includes(option.label) ?? false : answers[question.id] === option.label}
              onChange={event => {
                if (!question.multiple) { setAnswer(question.id, option.label); return; }
                const checked = event.currentTarget.checked;
                setChoices(current => ({ ...current, [question.id]: checked ? [...current[question.id] ?? [], option.label]
                  : (current[question.id] ?? []).filter(label => label !== option.label) }));
              }} />
            <span>{option.label}{option.description ? <small>{option.description}</small> : null}</span>
          </label>)}
          {question.allow_custom ? <input type={question.secret ? 'password' : 'text'} autoComplete="off" maxLength={2000} value={
            !question.multiple && question.options.some(option => option.label === answers[question.id]) ? '' : answers[question.id] ?? ''
          } aria-label={question.options.length ? '自定义回答' : question.question}
            placeholder={question.options.length ? '也可以输入自己的回答' : '输入回答'}
            onChange={event => setAnswer(question.id, event.target.value)}
            onKeyDown={event => {
              if (event.key === 'Enter' && !event.nativeEvent.isComposing && event.keyCode !== 229) {
                event.preventDefault();
                if (!event.repeat && !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey) void submit();
              }
            }} /> : null}
        </fieldset>)}
      </div>
      <footer><button type="button" className="btn btn-primary" disabled={disabled || !canSubmit || phase === 'sending'}
        onClick={() => void submit()}>{phase === 'sending' ? '正在提交…' : '提交回答'}</button></footer>
    </> : <p role="status">{phase === 'sent' ? '回答已提交，等待执行器继续。'
      : phase === 'expired' ? '此追问已结束。' : '回答送达状态待确认。'}</p>}
  </section>;
}
