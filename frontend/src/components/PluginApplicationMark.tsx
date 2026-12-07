import { useState } from 'react';
import type { PluginApplication } from '../data/quickAccess';
import { navigationItems } from '../navigation';
import { pluginApplicationIcon } from './PluginApplicationIcon';

export type ApplicationMark = { image?: string; Glyph?: ReturnType<typeof pluginApplicationIcon>; initials: string };

export function pluginApplicationMarks(apps: PluginApplication[]): Map<string, ApplicationMark> {
  const images = new Set<string>();
  const glyphs = new Set(navigationItems.map(item => item.icon));
  const initials = new Set<string>();
  return new Map([...apps].sort((a, b) => a.id.localeCompare(b.id)).map(app => {
    const brand = app.defaultView.plugin_icon;
    const Glyph = pluginApplicationIcon(app.views[0].icon);
    const image = brand && !images.has(brand.sha256) ? brand.url : undefined;
    if (brand) images.add(brand.sha256);
    const showGlyph = !glyphs.has(Glyph);
    glyphs.add(Glyph);
    const letters = Array.from(app.name.replace(/[^\p{L}\p{N}]+/gu, '') || app.id);
    const short = letters.slice(0, 2).join('').toUpperCase();
    let initialsLabel = short;
    for (let index = 2; initials.has(initialsLabel); index++) initialsLabel = letters[0].toUpperCase() + index;
    initials.add(initialsLabel);
    return [app.id, { image, Glyph: showGlyph ? Glyph : undefined, initials: initialsLabel }];
  }));
}

export function PluginApplicationMark({ mark, size = 20 }: { mark: ApplicationMark; size?: number }) {
  const [failedUrl, setFailedUrl] = useState('');
  const { image, Glyph, initials } = mark;
  if (image && image !== failedUrl) {
    return <img className="plugin-application-mark" src={image} alt="" width={size} height={size}
      decoding="async" draggable={false} onError={() => setFailedUrl(image)} />;
  }
  if (Glyph) return <Glyph size={size} aria-hidden="true" />;
  return <span className="plugin-application-initials" aria-hidden="true">{initials}</span>;
}
