import assert from 'node:assert/strict';
import { presentRunFailure } from '../src/pages/runFailurePresentation.ts';

const cases = [
  ['AI Service rejected inference (HTTP 401)', '模型服务未通过身份验证', /API Key/],
  ['HTTP 429: insufficient_quota', '模型服务暂时无法处理请求', /额度/],
  ['unsupported parameter reasoning_effort', '当前模型不支持这项请求设置', /模型目录/],
  ['ECONNRESET while connecting to provider', '暂时无法连接模型服务', /网络/],
  ['opaque runner diagnostic', '本次运行未完成', /运行记录/],
] as const;

for (const [error, headline, guidance] of cases) {
  const result = presentRunFailure(error);
  assert.equal(result.headline, headline);
  assert.match(result.guidance, guidance);
}

console.log(`run failure presentation: ${cases.length} recognized and fallback categories passed`);
