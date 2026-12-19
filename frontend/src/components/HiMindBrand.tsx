export const brandMotto = '独立思考，共同成事。';

export function HiMindIcon({ size, className }: { size: 18 | 40 | 64; className?: string }) {
  const src = size === 18 ? '/brand/himind-app-18.svg' : '/brand/himind-app.svg';
  return <img src={src} className={className ? 'himind-icon ' + className : 'himind-icon'} width={size} height={size} alt="" draggable={false} />;
}

export function FirstWorkspaceTitle({ title }: { title: string }) {
  return <div className="himind-first-workspace">
    <HiMindIcon size={40} />
    <div>
      <h2 tabIndex={-1} data-conversation-entry>{title}</h2>
      <p>{brandMotto}</p>
    </div>
  </div>;
}
