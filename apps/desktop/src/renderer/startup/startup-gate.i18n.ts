import { defineMessages } from '../i18n'

export const startupMessages = defineMessages({
  en: {
    'startup.waiting': 'Starting the background service…',
    'startup.slow': 'This is taking longer than usual.',
    'startup.logs': 'View logs',
  },
  zh: {
    'startup.waiting': '正在启动后台服务…',
    'startup.slow': '启动时间较长，仍在连接后台服务。',
    'startup.logs': '查看日志',
  },
  th: {
    'startup.waiting': 'กำลังเริ่มบริการเบื้องหลัง…',
    'startup.slow': 'ใช้เวลานานกว่าปกติ ยังเชื่อมต่อบริการเบื้องหลังอยู่',
    'startup.logs': 'ดูบันทึก',
  },
})
