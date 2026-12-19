/** First available member is the recommended starting point. Never use these groups for authorization. */
export const extensionScenarios = [
  ['个人工作台', 'work-log skill.work-log dingtalk-inbox workflow.daily-work-log'],
  ['素材采集与创作', 'media-library media-downloader-assistant media-downloader skill.media-creation-assistant workflow.media-kit-production media-studio media-toolkit media-ai'],
  ['视频与设备', 'workflow.video-to-motion skill.video-motion-authoring motion-composer iostudio skill.iostudio-debug-assistant skill.device-integration expert.device-integration-engineer'],
  ['微信交付', 'workflow.wechat-miniprogram-ci-delivery workflow.wx-venue-upload wechat-miniprogram-tools com.mrbaoquan.skill.wechat-miniprogram-assistant'],
  ['界面设计', 'skill.ui-ux-design-assistant workflow.ui-craft-team skill.software-ui-spec skill.ui-craft skill.ui-accessibility expert.interaction-designer ui-ux-design-tools'],
  ['协作与交付', 'workflow.software-delivery workflow.software-release skill.long-task-driver skill.software-distribution skill.engineering-delivery skill.product-requirements skill.quality-verification expert.product-designer expert.software-engineer expert.quality-engineer'],
  ['展项与 AndX', 'skill.exhibit-experience workflow.exhibit-web-development workflow.exhibit-development skill.andx-platform-integration workflow.andx-custom-page-delivery skill.exhibit-experience-direction skill.exhibit-development skill.exhibit-web-development expert.exhibit-experience-designer exhibit-development-tools skill.andx-custom-page-development andx-custom-page-tools'],
  ['行业与 Unity', 'com.mrbaoquan.skill.unihper-unity-development skill.upm-package-development skill.unity-cn-en-localization skill.krpano-tour-assistant skill.game-design skill.realtime-development skill.technical-art expert.game-designer expert.realtime-engineer expert.technical-artist'],
  ['开发工具', 'skill.extension-authoring skill.archify archify skill.architecture-method expert.technical-architect skill.workspace-context skill.git-svn-commit-summary disk-maintenance skill.mcp-experience-feedback'],
  ['开源动态', 'workflow.tech-radar tech-radar'],
].map(([name, ids]) => ({name, ids: ids.split(' ').map(id => id.startsWith('com.') ? id : 'com.himind.' + id)}));

const mediaSections = new Map([
  ['搜索与采集', 'search discovery download acquisition ingest source remote bookmark account'],
  ['资产与选片', 'asset selection holdings organize segment comments'],
  ['生成与处理', 'image audio music analysis generation ai provider conversation'],
  ['存储与维护', 'backup transfer repository index ui legacy runtime catalog contract maintenance'],
].flatMap(([label, keys]) => keys.split(' ').map(key => [key, label] as const)));

export function mediaSection(id: string) {
  return mediaSections.get(id.split('.')[1]) ?? '其他';
}
