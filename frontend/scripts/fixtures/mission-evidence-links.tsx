import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { MissionEvidence, MissionTaskEvidence } from '/src/pages/MissionEvidence';
import '/src/appearance/bootstrap';
import '/styles.css';
const plan = 'a'.repeat(64), stamp = '2026-12-02T08:00:00Z';
const spec = (id, repair_of = '') => ({ id, title: `交付 ${id}`, objective: '', depends_on: [], read_paths: [], write_paths: [], acceptance_criteria: [], required_checks: [], execution: { role_id: 'reviewer', executor: 'personal.codex', model: '' }, repair_of });
function data(rejected) {
  const old = { spec: spec('old'), status: 'failed', attempt_run_id: 'old-impl', verification_run_id: 'old-review', verification_passed: false, evidence_refs: [] };
  const current = { spec: spec('current', 'old'), status: rejected ? 'failed' : 'completed', attempt_run_id: 'current-impl', verification_run_id: 'current-review', verification_passed: !rejected, evidence_refs: ['local-run:current-impl'] };
  const missing = { spec: spec('missing'), status: 'ready', attempt_run_id: '', verification_run_id: '', verification_passed: null, evidence_refs: [] };
  const mission = { mission_id: 'evidence-mission', status: 'active', title: '来源运行关联', workspace: { root: 'C:/fixture' }, tasks: [old, current, missing], plan_sha256: plan, confirmation: { plan_sha256: plan } };
  const event = (id, type, task, payload, sequence) => ({ event_id: id, mission_id: mission.mission_id, task_id: task, event_type: type, payload, sequence, occurred_at: stamp, summary: id });
  const checked = { plan_sha256: plan, implementation_run_id: current.attempt_run_id, verification_run_id: current.verification_run_id, passed: !rejected, checks: [{ command: 'fixture-check', exit_code: rejected ? 1 : 0 }], ...(rejected ? { reviewer_output: '当前核验失败正文' } : {}) };
  const events = [
    event('old-checked', 'host_verification_checked', 'old', { plan_sha256: plan, implementation_run_id: 'old-impl', verification_run_id: 'old-review', passed: false, reviewer_output: '旧尝试失败证据' }, 1),
    event('current-implementation', 'task_awaiting_verification', 'current', { run_id: 'current-impl', result: '当前实现正文' }, 2),
    event('current-started', 'verification_started', 'current', { implementation_run_id: 'current-impl', verification_run_id: 'current-review' }, 3),
    event('current-checked', 'host_verification_checked', 'current', checked, 4),
    event('decoy-plan', 'host_verification_checked', 'current', { ...checked, plan_sha256: 'b'.repeat(64), reviewer_output: 'DECOY错误计划' }, 5),
    event('decoy-run', 'host_verification_checked', 'current', { ...checked, verification_run_id: 'other-review', reviewer_output: 'DECOY错误运行' }, 6),
  ];
  return { mission, current, missing, events };
}
window.evidenceLinkClicks = [];
const openRun = id => window.evidenceLinkClicks.push(id);
function App() {
  const [rejected, setRejected] = useState(false); window.evidenceLinksFixture = { setRejected };
  const source = data(rejected);
  return <main className="main-content"><h1>交付来源关联</h1><section aria-label="交付概览"><MissionEvidence mission={source.mission} events={source.events} onOpenRun={openRun} /></section>
    <section aria-label="当前尝试"><MissionTaskEvidence mission={source.mission} task={source.current} events={source.events} onOpenRun={openRun} /></section>
    <section aria-label="缺少运行引用"><MissionTaskEvidence mission={source.mission} task={source.missing} events={source.events} onOpenRun={openRun} /></section>
  </main>;
}
createRoot(document.getElementById('root')).render(<App />);
