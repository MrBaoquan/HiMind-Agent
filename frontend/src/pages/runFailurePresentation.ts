export type RunFailurePresentation = { headline: string; guidance: string };

export function presentRunFailure(error: string): RunFailurePresentation {
  const value = error.trim();
  const normalized = value.toLowerCase();
  if (/\b401\b|unauthorized|invalid api key|authentication failed|凭据无效|认证失败/.test(normalized)) {
    return { headline: '模型服务未通过身份验证', guidance: '到模型服务设置检查 API Key 和服务地址，再重试这次运行。' };
  }
  if (/\b429\b|quota|rate.?limit|insufficient.?quota|额度|配额|频率限制/.test(normalized)) {
    return { headline: '模型服务暂时无法处理请求', guidance: '检查服务额度和请求频率限制，等待额度恢复后再重试。' };
  }
  if (/unsupported parameter|unknown parameter|invalid parameter|unsupported.*(reasoning|effort)|不支持.*参数|无效参数|参数.*不支持/.test(normalized)) {
    return { headline: '当前模型不支持这项请求设置', guidance: '到模型服务的模型目录检查模型能力和请求参数，再重试。' };
  }
  if (/\b(timeout|timed out|econnreset|econnrefused|enotfound|network|connection reset)\b|网络不可用|连接超时|无法连接/.test(normalized)) {
    return { headline: '暂时无法连接模型服务', guidance: '检查服务地址和本机网络连接，恢复后重试。' };
  }
  return { headline: '本次运行未完成', guidance: '打开运行记录查看技术详情，修复对应服务后重试。' };
}
