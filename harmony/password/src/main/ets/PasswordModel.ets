// 密码库的纯函数模型：目录树、应用匹配、搜索与展示格式。
// 不接触 Rust 模块与剪贴板，供 test-application.cjs 直接单测。

/** 本地镜像中的一个目录或条目 */
export interface PasswordItem {
  /** 当前层级名称，不含父路径与 .gpg 后缀 */
  name: string
  /** 相对路径；目录不含尾斜杠，条目含 .gpg 后缀 */
  path: string
  directory: boolean
  /** 目录递归包含的条目数；条目为 0 */
  entryCount: number
}

/** 应用匹配命中项 */
export interface MatchHit {
  file: string
  /** exact：条目名与目录名都与应用名一致；directory：仅同目录 */
  kind: 'exact' | 'directory'
}

/** 解密后用于列表展示的条目摘要（仅内存缓存，不落盘） */
export interface EntryDigest {
  file: string
  login: string
  hasOtp: boolean
}

const ENTRY_SUFFIX = '.gpg'

export function entryTitle(file: string): string {
  const base = file.substring(file.lastIndexOf('/') + 1)
  return base.endsWith(ENTRY_SUFFIX) ? base.substring(0, base.length - ENTRY_SUFFIX.length) : base
}

export function directoryOf(file: string): string {
  const slash = file.lastIndexOf('/')
  return slash < 0 ? '' : file.substring(0, slash)
}

/** 名称含中日韩文字时视为应用名（pass 库里网站目录多为 ASCII 域名） */
export function isAppName(name: string): boolean {
  for (const ch of name) {
    const code = ch.codePointAt(0) ?? 0
    if (code >= 0x4E00 && code <= 0x9FFF) {
      return true
    }
  }
  return false
}

function countUnder(entries: string[], prefix: string): number {
  let count = 0
  for (const file of entries) {
    if (prefix === '') {
      count += 1
    } else if (file.startsWith(prefix + '/')) {
      count += 1
    }
  }
  return count
}

/** 列出某目录下的子目录与条目；目录在前，各自按名称排序 */
export function listItems(entries: string[], prefix: string): PasswordItem[] {
  const directories: string[] = []
  const files: string[] = []
  for (const file of entries) {
    const rest = prefix === '' ? file : (file.startsWith(prefix + '/') ? file.substring(prefix.length + 1) : '')
    if (rest === '') {
      continue
    }
    const slash = rest.indexOf('/')
    if (slash < 0) {
      files.push(file)
    } else {
      const name = rest.substring(0, slash)
      const path = prefix === '' ? name : prefix + '/' + name
      if (!directories.includes(path)) {
        directories.push(path)
      }
    }
  }
  const items: PasswordItem[] = directories.map((path: string): PasswordItem => {
    const item: PasswordItem = {
      name: path.substring(path.lastIndexOf('/') + 1),
      path,
      directory: true,
      entryCount: countUnder(entries, path)
    }
    return item
  })
  items.sort((a, b) => a.name.localeCompare(b.name))
  const entryItems: PasswordItem[] = files.map((file: string): PasswordItem => {
    const item: PasswordItem = {
      name: entryTitle(file),
      path: file,
      directory: false,
      entryCount: 0
    }
    return item
  })
  entryItems.sort((a, b) => a.name.localeCompare(b.name))
  return items.concat(entryItems)
}

/** chips 排序用的中间计数 */
interface ChipCount {
  name: string
  count: number
}

/** 首页应用匹配 chips：顶层应用名目录，按命中条目数降序 */
export function appChips(entries: string[]): string[] {
  const chips: ChipCount[] = []
  for (const file of entries) {
    const slash = file.indexOf('/')
    if (slash <= 0) {
      continue
    }
    const top = file.substring(0, slash)
    if (!isAppName(top)) {
      continue
    }
    const existing = chips.find(chip => chip.name === top)
    if (existing) {
      existing.count += 1
    } else {
      chips.push({ name: top, count: 1 })
    }
  }
  chips.sort((a, b) => a.count === b.count ? a.name.localeCompare(b.name) : b.count - a.count)
  return chips.map(chip => chip.name)
}

/** 按应用名匹配条目：同名目录下的条目，条目名与应用名一致者排最前 */
export function matchEntries(entries: string[], app: string): MatchHit[] {
  const hits: MatchHit[] = []
  for (const file of entries) {
    const directory = directoryOf(file)
    if (directory !== app && !directory.startsWith(app + '/')) {
      continue
    }
    const exact = directory === app && entryTitle(file) === app
    hits.push({ file, kind: exact ? 'exact' : 'directory' })
  }
  hits.sort((a, b) => (a.kind === b.kind ? a.file.localeCompare(b.file) : a.kind === 'exact' ? -1 : 1))
  return hits
}

/** 搜索：匹配条目路径任意位置，忽略大小写 */
export function filterEntries(entries: string[], query: string): string[] {
  const needle = query.trim().toLowerCase()
  if (needle === '') {
    return []
  }
  return entries.filter(file => file.toLowerCase().includes(needle))
}

/** 固定长度掩码，避免泄露密码长度 */
export function maskPassword(): string {
  return '••••••••••••'
}

/** TOTP 验证码从中间加空格，便于照抄：592841 → 592 841 */
export function formatOtp(code: string): string {
  const half = Math.ceil(code.length / 2)
  return code.substring(0, half) + ' ' + code.substring(half)
}

/** 汇总解密摘要：同一路径保留先解出的一份 */
export function digestMap(digests: EntryDigest[]): Map<string, EntryDigest> {
  const map = new Map<string, EntryDigest>()
  for (const digest of digests) {
    if (!map.has(digest.file)) {
      map.set(digest.file, digest)
    }
  }
  return map
}
