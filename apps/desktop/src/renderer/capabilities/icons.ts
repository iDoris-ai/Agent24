import type { IconName } from '../components/Icon'

// Line icon of each sidebar entry and capability row; unknown ids use 'box'.
export const NAV_ICON: Record<string, IconName> = {
  home: 'home', assistant: 'chat', documents: 'doc', localModels: 'spark', voice: 'mic', knowledgeBase: 'book', mediaBase: 'image', ark: 'book',
  design: 'grid', create: 'video', tools: 'box', memory: 'mark', schedules: 'clock', communication: 'mail', capabilities: 'plug', settings: 'sliders',
}
