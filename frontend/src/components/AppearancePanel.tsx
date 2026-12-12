import { useId, useState } from 'react';
import { Check, RotateCcw } from 'lucide-react';
import { DEFAULT_APPEARANCE } from '../appearance/model';
import type { AppearancePatch, AppearancePreferences, ColorMode, ConversationFontSize, InformationDensity } from '../appearance/model';
import { useAppearance } from '../appearance/store';
import '../appearance/bootstrap';
import { visualStyles } from '../themes/registry';
import './AppearancePanel.css';

function values(preferences: Readonly<AppearancePreferences>): AppearancePatch {
  const { styleId, colorMode, density, conversationFontSize } = preferences;
  return { styleId, colorMode, density, conversationFontSize };
}

export function AppearancePanel() {
  const { preferences, saving, error, updateAppearance } = useAppearance();
  const [before, setBefore] = useState<AppearancePreferences | null>(null);
  const id = useId();
  function change(patch: AppearancePatch) {
    setBefore(current => current ?? preferences);
    updateAppearance(patch);
  }
  return <section className="appearance-panel" aria-label="外观设置">
    <div className="appearance-settings">
      <label className="appearance-setting" data-setting="theme" htmlFor={`${id}-mode`}><span><strong>明暗模式</strong><small>跟随系统会自动响应系统外观。</small></span>
        <select id={`${id}-mode`} aria-label="界面主题" value={preferences.colorMode} onChange={event => change({ colorMode: event.target.value as ColorMode })}><option value="system">跟随系统</option><option value="light">浅色</option><option value="dark">深色</option></select>
      </label>
      <label className="appearance-setting" data-setting="density" htmlFor={`${id}-density`}><span><strong>信息密度</strong><small>调整列表和控件的间距。</small></span>
        <select id={`${id}-density`} aria-label="信息密度" value={preferences.density} onChange={event => change({ density: event.target.value as InformationDensity })}><option value="compact">紧凑</option><option value="comfortable">舒适</option></select>
      </label>
      <label className="appearance-setting" data-setting="conversation-font" htmlFor={`${id}-font`}><span><strong>对话阅读字号</strong><small>仅调整对话正文。</small></span>
        <select id={`${id}-font`} aria-label="对话阅读字号" value={preferences.conversationFontSize} onChange={event => change({ conversationFontSize: Number(event.target.value) as ConversationFontSize })}><option value="14">14 px</option><option value="16">16 px</option><option value="18">18 px</option></select>
      </label>
    </div>
    <div className="appearance-section-title" id={`${id}-style`} data-setting="visual-style"><h2>视觉风格</h2><span>风格、明暗和密度分别选择。</span></div>
    <div className="appearance-style-options" role="group" aria-labelledby={`${id}-style`}>
      {visualStyles.map(style => <button type="button" key={style.id} className="appearance-style-option"
        aria-label={`使用 ${style.name} 风格`} aria-pressed={preferences.styleId === style.id} onClick={() => change({ styleId: style.id })}>
        <span className="appearance-style-preview" data-preview-style={style.id} aria-hidden="true">
          <span className="appearance-preview-rail"><b /><i /><i /><i /><i /></span>
          <span className="appearance-preview-body"><strong /><span /><span /><em /></span>
        </span>
        <span className="appearance-style-caption"><strong>{style.name}</strong>{preferences.styleId === style.id ? <Check size={15} aria-hidden="true" /> : null}</span>
        <small>{style.description}</small>
      </button>)}
    </div>
    <div className="appearance-footer"><span role="status">{error || (saving ? '正在保存外观…' : '更改即时应用')}</span><div>
      {before ? <button type="button" className="btn" onClick={() => { updateAppearance(values(before)); setBefore(null); }}>撤销本次更改</button> : null}
      <button type="button" className="btn" onClick={() => change(values(DEFAULT_APPEARANCE))}><RotateCcw size={14} />恢复默认外观</button>
      {error ? <button type="button" className="btn" onClick={() => updateAppearance(values(preferences))}>重试保存</button> : null}
    </div></div>
  </section>;
}
