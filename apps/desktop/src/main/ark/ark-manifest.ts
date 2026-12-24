// 方舟 Ark 的下载清单：固定版本、固定 sha256。
//
// 全部来自 Kiwix 官方 download.kiwix.org（会 302 到各地镜像，所以不限制跳转后的
// 域名，只认 https 和这里的 sha256）。资料 sha256 取自官方同名 .sha256 文件；
// 阅读器官方只给 md5，sha256 是 2026-12-24 下载后核过 md5 再算的。
//
// 换版本：改 url / bytes / sha256 三项，旧文件会因为 sha256 不符被当作未安装。

export interface ArkRuntimeEntry {
  arch: 'arm64' | 'x64'
  url: string
  bytes: number
  sha256: string
  /** 压缩包里 kiwix-serve 的相对路径。 */
  serveBinary: string
}

export interface ArkPackEntry {
  id: string
  url: string
  /** 下载后存放的文件名（放在 library/ 下）。 */
  file: string
  bytes: number
  sha256: string
  lang: string
  default: boolean
  title: { en: string; zh: string; th: string }
  summary: { en: string; zh: string; th: string }
}

const KIWIX = 'https://download.kiwix.org'

export const ARK_RUNTIMES: readonly ArkRuntimeEntry[] = [
  {
    arch: 'arm64',
    url: `${KIWIX}/release/kiwix-tools/kiwix-tools_macos-arm64-4.0.0.tar.gz`,
    bytes: 9_962_585,
    sha256: '05517a349f61a4166e8311ed2c7dff067e9055d6c91016c8e10918e4be1f4af9',
    serveBinary: 'kiwix-tools_macos-arm64-4.0.0/kiwix-serve',
  },
  {
    arch: 'x64',
    url: `${KIWIX}/release/kiwix-tools/kiwix-tools_macos-x86_64-4.0.0.tar.gz`,
    bytes: 10_650_561,
    sha256: 'ee5cc55bbfc19e53de363f7522d766327e2ffe7ce1c51a5dfa780dd7268c0fa4',
    serveBinary: 'kiwix-tools_macos-x86_64-4.0.0/kiwix-serve',
  },
]

export const ARK_PACKS: readonly ArkPackEntry[] = [
  // ── 求生基础包（default）约 1.2 GB ──
  {
    id: 'zh-medicine',
    url: `${KIWIX}/zim/wikipedia/wikipedia_zh_medicine_maxi_2026-12.zim`,
    file: 'wikipedia_zh_medicine_maxi_2026-12.zim',
    bytes: 458_712_933,
    sha256: '49a6d61ce3ab500fd31de5b3ee158751e8c218f11a20d787db32227b49e77190',
    lang: 'zh',
    default: true,
    title: { en: 'Chinese Medical Encyclopedia', zh: '中文医学百科', th: 'สารานุกรมการแพทย์ภาษาจีน' },
    summary: {
      en: 'Medicine articles from Chinese Wikipedia, with pictures.',
      zh: '中文维基百科的医学条目，带图。',
      th: 'บทความการแพทย์จากวิกิพีเดียภาษาจีน พร้อมภาพประกอบ',
    },
  },
  {
    id: 'post-disaster',
    url: `${KIWIX}/zim/other/zimgit-post-disaster_en_2024-05.zim`,
    file: 'zimgit-post-disaster_en_2024-05.zim',
    bytes: 644_665_513,
    sha256: '0ba9bb358b768b94eb0d7920752fe356bf097de514ee61843f3a4da6cce174f8',
    lang: 'en',
    default: true,
    title: { en: 'Post-Disaster Survival Library', zh: '灾后生存手册', th: 'คลังความรู้เอาชีวิตรอดหลังภัยพิบัติ' },
    summary: {
      en: 'Water, food, shelter, first aid and repair guides.',
      zh: '净水、食物、搭建、急救和修理指南（英文）。',
      th: 'คู่มือน้ำ อาหาร ที่พัก ปฐมพยาบาล และการซ่อมแซม (ภาษาอังกฤษ)',
    },
  },
  {
    id: 'medicine',
    url: `${KIWIX}/zim/other/zimgit-medicine_en_2024-08.zim`,
    file: 'zimgit-medicine_en_2024-08.zim',
    bytes: 70_179_585,
    sha256: 'a86c31b93e9800aae2cd812ef18cbf9c087a7537784c62fbc259db7f9f9d18c0',
    lang: 'en',
    default: true,
    title: { en: 'Field Medicine', zh: '急救医学', th: 'การแพทย์ภาคสนาม' },
    summary: {
      en: 'First aid and medical references for when no doctor is near.',
      zh: '身边没有医生时用的急救和医疗参考（英文）。',
      th: 'ปฐมพยาบาลและข้อมูลการแพทย์เมื่อไม่มีหมออยู่ใกล้ (ภาษาอังกฤษ)',
    },
  },
  {
    id: 'water',
    url: `${KIWIX}/zim/other/zimgit-water_en_2024-08.zim`,
    file: 'zimgit-water_en_2024-08.zim',
    bytes: 20_924_451,
    sha256: '392c7bc970a44fddd61dd17f6eabf1f4e21936f2d5c27c83093e1dc475cb56b6',
    lang: 'en',
    default: true,
    title: { en: 'Water Treatment', zh: '净水', th: 'การบำบัดน้ำ' },
    summary: {
      en: 'How to find, filter and disinfect drinking water.',
      zh: '怎么找水、过滤和消毒饮用水（英文）。',
      th: 'วิธีหา กรอง และฆ่าเชื้อน้ำดื่ม (ภาษาอังกฤษ)',
    },
  },
  {
    id: 'survivors',
    url: `${KIWIX}/zim/other/survivors_en_all_maxi_2026-12.zim`,
    file: 'survivors_en_all_maxi_2026-12.zim',
    bytes: 94_953_430,
    sha256: '9748180941e5fa65b336d1a4f0080dd405d64052d13e60ed998fc0e0a89442e6',
    lang: 'en',
    default: true,
    title: { en: 'Survival Notes', zh: '求生资料', th: 'บันทึกการเอาชีวิตรอด' },
    summary: {
      en: 'Practical survival skills collected by survivors.',
      zh: '求生者整理的实用求生技能（英文）。',
      th: 'ทักษะเอาชีวิตรอดที่ผู้รอดชีวิตรวบรวมไว้ (ภาษาอังกฤษ)',
    },
  },
  // ── 更多资料（按需下载，几个 G，不默认下）──
  {
    id: 'ready-gov',
    url: `${KIWIX}/zim/zimit/ready.gov_en_all_2026-10.zim`,
    file: 'ready.gov_en_all_2026-10.zim',
    bytes: 2_063_895_408,
    sha256: 'c88ce03db2a6dd855c1075d87abb6dceac678718e0dd3fa7912009469b9ca225',
    lang: 'en',
    default: false,
    title: { en: 'Ready.gov Preparedness', zh: '美国官方防灾指南', th: 'คู่มือเตรียมรับภัยพิบัติ Ready.gov' },
    summary: {
      en: 'US government guides for floods, quakes, fires and outages.',
      zh: '美国政府的洪水、地震、火灾、停电应对指南（英文）。',
      th: 'คู่มือรัฐบาลสหรัฐฯ รับมือน้ำท่วม แผ่นดินไหว ไฟไหม้ และไฟดับ (ภาษาอังกฤษ)',
    },
  },
  {
    id: 'trueprepper',
    url: `${KIWIX}/zim/other/trueprepper.com_en_all_2026-05.zim`,
    file: 'trueprepper.com_en_all_2026-05.zim',
    bytes: 1_423_584_895,
    sha256: '64ddae8ca29ca24db23fae403f12af510f3f3119e09933974e91c899b41be940',
    lang: 'en',
    default: false,
    title: { en: 'TruePrepper', zh: '备灾实操', th: 'TruePrepper' },
    summary: {
      en: 'Hands-on prepping: storage, gear, power and home safety.',
      zh: '囤货、装备、供电和居家安全的实操文章（英文）。',
      th: 'การเตรียมตัวภาคปฏิบัติ: เสบียง อุปกรณ์ ไฟฟ้า และความปลอดภัยในบ้าน (ภาษาอังกฤษ)',
    },
  },
  {
    id: 'en-medicine',
    url: `${KIWIX}/zim/wikipedia/wikipedia_en_medicine_nopic_2026-10.zim`,
    file: 'wikipedia_en_medicine_nopic_2026-10.zim',
    bytes: 1_047_708_415,
    sha256: '718fadad40b3491be3fa8f95181a948e4d726f97a79a14e0ef1b90c6b2b03625',
    lang: 'en',
    default: false,
    title: { en: 'English Medical Encyclopedia', zh: '英文医学百科', th: 'สารานุกรมการแพทย์ภาษาอังกฤษ' },
    summary: {
      en: 'All medicine articles from English Wikipedia, text only.',
      zh: '英文维基百科的全部医学条目，纯文字。',
      th: 'บทความการแพทย์ทั้งหมดจากวิกิพีเดียภาษาอังกฤษ เฉพาะข้อความ',
    },
  },
]
