import { useState } from 'react';
import { days, defaultTime, describeTime, encodeTime, frequencies, hourSteps, minuteSteps, parseTime, twoDigits, type ScheduleTime } from './scheduleTime';

type Props = { value: string; zone: string; onChange: (value: string) => void };

function ClockSelect({ label, count, value, onChange }: {
  label: string; count: number; value: number; onChange: (value: number) => void;
}) {
  return (
    <select aria-label={label} value={value} onChange={event => onChange(Number(event.target.value))}>
      {Array.from({ length: count }, (_, n) => <option key={n} value={n}>{twoDigits(n)}</option>)}
    </select>
  );
}

export function ScheduleTimePicker({ value, zone, onChange }: Props) {
  const parsed = parseTime(value);
  // Keep unshown choices while switching modes, including the clock behind an interval.
  const [memory, setMemory] = useState(parsed ?? defaultTime);
  const time = parsed ?? memory;
  const { frequency, hour, minute, weekdays, monthDay, unit, step } = time;
  function update(patch: Partial<ScheduleTime>) {
    const next = { ...memory, ...patch };
    setMemory(next);
    onChange(encodeTime(next));
  }
  function toggleDay(n: number) {
    const selected = weekdays.includes(n);
    if (selected && weekdays.length === 1) return;
    update({ weekdays: selected ? weekdays.filter(d => d !== n) : [...weekdays, n].sort((a, b) => a - b) });
  }

  return (
    <div className="schedule-time-picker">
      {!parsed && <div className="schedule-time-hint">已保留自定义周期。选择新周期后将替换原设置。</div>}
      <div className="schedule-time-options" role="group" aria-label="重复周期">
        {frequencies.map(([id, label]) => (
          <button type="button" key={id} aria-pressed={parsed?.frequency === id}
            onClick={() => { if (parsed?.frequency !== id) update({ frequency: id }); }}>{label}</button>
        ))}
      </div>
      {parsed && <>
        {frequency === 'weekly' && (
          <div className="schedule-time-days" role="group" aria-label="运行日，可多选">
            {days.map((label, index) => {
              const pressed = weekdays.includes(index + 1);
              return <button type="button" key={label} aria-pressed={pressed}
                aria-disabled={pressed && weekdays.length === 1}
                onClick={() => toggleDay(index + 1)}>{label}</button>;
            })}
          </div>
        )}
        <div className="schedule-time-controls">
          {frequency === 'monthly' && <label>运行日期
            <select value={monthDay} onChange={event => update({ monthDay: Number(event.target.value) })}>
              {Array.from({ length: 31 }, (_, i) => <option key={i} value={i + 1}>{i + 1} 日</option>)}
            </select>
          </label>}
          {frequency === 'interval' ? <>
            <label>运行间隔
              <select value={unit + step} onChange={event => {
                const option = event.target.selectedOptions[0];
                update({ unit: option.dataset.unit === 'minutes' ? 'minutes' : 'hours', step: Number(option.dataset.step) });
              }}>
                {minuteSteps.map(n => <option key={'m' + n} value={'minutes' + n} data-unit="minutes" data-step={n}>每 {n} 分钟</option>)}
                {hourSteps.map(n => <option key={'h' + n} value={'hours' + n} data-unit="hours" data-step={n}>每 {n} 小时</option>)}
              </select>
            </label>
            {unit === 'hours' && <div className="schedule-clock">
              <span>触发分钟</span>
              <ClockSelect label="触发分钟" value={minute} count={60} onChange={n => update({ minute: n })} />
            </div>}
          </> : <div className="schedule-clock" role="group" aria-label="执行时间">
            <span>执行时间</span>
            <ClockSelect label="小时" value={hour} count={24} onChange={n => update({ hour: n })} />
            <b aria-hidden="true">:</b>
            <ClockSelect label="分钟" value={minute} count={60} onChange={n => update({ minute: n })} />
          </div>}
        </div>
      </>}
      <div className="schedule-time-hint" aria-live="polite">
        <strong>{describeTime(value)}</strong><span>{zone}</span>
        {parsed && frequency === 'monthly' && monthDay > 28 && <span>没有该日期的月份会跳过</span>}
      </div>
    </div>
  );
}
