// The scheduler owns next_run_at. Only encode rules the editor can round-trip.
export const frequencies = [
  ['daily', '每天'], ['weekdays', '周一至周五'], ['weekly', '每周'],
  ['monthly', '每月'], ['interval', '按间隔'],
] as const;
export type Frequency = typeof frequencies[number][0];
export const days = ['周一', '周二', '周三', '周四', '周五', '周六', '周日'];
// Divisors keep the spacing constant when the hour or day rolls over.
export const minuteSteps = [1, 2, 3, 4, 5, 6, 10, 12, 15, 20, 30];
export const hourSteps = [1, 2, 3, 4, 6, 8, 12];
export const twoDigits = (value: number) => String(value).padStart(2, '0');

export type ScheduleTime = {
  frequency: Frequency;
  hour: number;
  minute: number;
  weekdays: number[];
  monthDay: number;
  unit: 'minutes' | 'hours';
  step: number;
};

export const defaultTime: ScheduleTime = {
  frequency: 'daily', hour: 9, minute: 0, weekdays: [1], monthDay: 1, unit: 'hours', step: 1,
};

function fixed(field: string, min: number, max: number) {
  return /^\d{1,2}$/.test(field) && Number(field) >= min && Number(field) <= max;
}

function interval(field: string, choices: number[]) {
  const amount = field === '*' ? 1 : Number(/^\*\/(\d+)$/.exec(field)?.[1]);
  return choices.includes(amount) ? amount : 0;
}

export function parseTime(value: string): ScheduleTime | null {
  const fields = value.trim().split(/\s+/);
  const [minute, hour, day, month, week] = fields;
  if (fields.length !== 5 || month !== '*') return null;
  if (day === '*' && week === '*') {
    const minutes = interval(minute, minuteSteps);
    if (hour === '*' && minutes) {
      return { ...defaultTime, frequency: 'interval', unit: 'minutes', step: minutes };
    }
    const hours = interval(hour, hourSteps);
    if (fixed(minute, 0, 59) && hours) {
      return { ...defaultTime, frequency: 'interval', minute: Number(minute), step: hours };
    }
  }
  if (!fixed(hour, 0, 23) || !fixed(minute, 0, 59)) return null;
  const base = { ...defaultTime, hour: Number(hour), minute: Number(minute) };
  if (day !== '*') {
    return week === '*' && fixed(day, 1, 31)
      ? { ...base, frequency: 'monthly', monthDay: Number(day) } : null;
  }
  if (week === '*') return base;
  if (week === '1-5') return { ...base, frequency: 'weekdays' };
  const selected = new Set<number>();
  for (const part of week.split(',')) {
    const match = /^([0-7])(?:-([0-7]))?$/.exec(part);
    if (!match) return null;
    const from = Number(match[1]);
    const to = Number(match[2] ?? match[1]);
    if (to < from) return null;
    for (let n = from; n <= to; n++) selected.add(n || 7);
  }
  return { ...base, frequency: 'weekly', weekdays: [...selected].sort((a, b) => a - b) };
}

export function encodeTime(time: ScheduleTime): string {
  const { frequency, hour, minute, step, unit, monthDay, weekdays } = time;
  if (frequency === 'interval') {
    const every = step === 1 ? '*' : '*/' + step;
    return (unit === 'hours' ? minute + ' ' + every : every + ' *') + ' * * *';
  }
  const day = frequency === 'monthly' ? monthDay : '*';
  const week = frequency === 'weekdays' ? '1-5' : frequency === 'weekly' ? weekdays.join(',') : '*';
  return [minute, hour, day, '*', week].join(' ');
}

export function describeTime(value: string) {
  const time = parseTime(value);
  if (!time) return '自定义周期';
  const { frequency, hour, minute, step, unit, monthDay, weekdays } = time;
  const clock = twoDigits(hour) + ':' + twoDigits(minute);
  switch (frequency) {
    case 'daily': return '每天 ' + clock;
    case 'weekdays': return '周一至周五 ' + clock;
    case 'weekly': return '每' + weekdays.map(n => days[n - 1]).join('、') + ' ' + clock;
    case 'monthly': return '每月 ' + monthDay + ' 日 ' + clock;
    case 'interval': {
      if (unit === 'minutes') return step === 1 ? '每分钟' : '每 ' + step + ' 分钟';
      const start = '00:' + twoDigits(minute);
      if (step === 1) return minute ? '每小时第 ' + minute + ' 分钟' : '每小时整点';
      return '每天 ' + start + ' 起，每 ' + step + ' 小时';
    }
  }
}
