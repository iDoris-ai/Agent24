// Domain OS packages the desktop may download. The registry names the GitHub
// release; trust is not this file. SHA256SUMS only detects a broken download.
// `agent24 os install` checks the Developer ID signature and files.json.

/** One downloadable domain package. The release host is fixed; `repo` selects the GitHub project. */
export interface OsPackageRow {
  name: string
  repo: string
  assetTemplate: string
  checksumFile: string
}

/** Id → allowed GitHub repo. Download prefix and the latest-release API are derived from `repo`, not stored separately.
 *  BundledOsSpec has no release repo, and locks/ has no Sin90 release row, so this table stays until a domain-package lock names it.
 */
export const OS_PACKAGE_REGISTRY = {
  sin90: {
    name: 'Sin90',
    repo: 'iDoris-ai/Sin90',
    assetTemplate: 'sin90-{version}-macos-{arch}.tar.gz',
    checksumFile: 'SHA256SUMS',
  },
} as const satisfies Record<string, OsPackageRow>

export type OsPackageRegistry = Readonly<Record<string, OsPackageRow>>

const GITHUB_REPO = /^[A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?\/[A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?$/
const ASSET_TEMPLATE = /^[A-Za-z0-9._-]*\{version\}[A-Za-z0-9._-]*\{arch\}[A-Za-z0-9._-]*$/
const CHECKSUM_FILE = /^[A-Za-z0-9._-]+$/
const MAC_ARCH = new Set(['arm64', 'x64'])

export interface OsPackageEntry {
  id: string
  name: string
  repo: string
  assetTemplate: string
  checksumFile: string
  releaseApi: string
  downloadPrefix: string
}

export interface ReleaseAsset {
  version: string
  tag: string
  assetName: string
  assetUrl: string
  checksumName: string
  checksumUrl: string
  bytes: number
}

function githubRepo(repo: string): string | null {
  if (!GITHUB_REPO.test(repo)) return null
  const [owner, name] = repo.split('/')
  if (!owner || !name || owner === '.' || owner === '..' || name === '.' || name === '..') return null
  return repo
}

function rowOf(value: OsPackageRow): OsPackageRow | null {
  if (typeof value !== 'object' || value === null) return null
  if (typeof value.name !== 'string' || value.name.length === 0 || value.name.length > 80) return null
  if (/[\r\n\0/\\]/.test(value.name)) return null
  const repo = typeof value.repo === 'string' ? githubRepo(value.repo) : null
  if (repo === null) return null
  if (typeof value.assetTemplate !== 'string' || !ASSET_TEMPLATE.test(value.assetTemplate)) return null
  if (typeof value.checksumFile !== 'string' || !CHECKSUM_FILE.test(value.checksumFile)) return null
  if (value.checksumFile === '.' || value.checksumFile === '..') return null
  return { name: value.name, repo, assetTemplate: value.assetTemplate, checksumFile: value.checksumFile }
}

function registryRows(registry?: OsPackageRegistry): OsPackageRegistry {
  return registry ?? (OS_PACKAGE_REGISTRY as OsPackageRegistry)
}

/** A row is usable only when its id is in the registry and its repo is a single GitHub owner/name. */
export function osPackageEntry(id: string, registry?: OsPackageRegistry): OsPackageEntry | null {
  const rows = registryRows(registry)
  if (!Object.hasOwn(rows, id)) return null
  const row = rowOf(rows[id]!)
  if (!row) return null
  return {
    id,
    name: row.name,
    repo: row.repo,
    assetTemplate: row.assetTemplate,
    checksumFile: row.checksumFile,
    releaseApi: `https://api.github.com/repos/${row.repo}/releases/latest`,
    downloadPrefix: `https://github.com/${row.repo}/releases/download/`,
  }
}

export function isRegisteredOsPackage(id: string): boolean {
  return osPackageEntry(id) !== null
}

/** `vX.Y.Z` only. Pre-releases and bare numbers are not a latest release. */
export function releaseVersion(tag: string): string | null {
  const match = /^v(\d+\.\d+\.\d+)$/.exec(tag)
  return match?.[1] ?? null
}

/** Negative when `a` is older. NaN when either side is not X.Y.Z. */
export function compareVersions(a: string, b: string): number {
  const parts = (value: string): number[] | null => {
    const nums = value.replace(/^v/, '').split('.')
    if (nums.length !== 3) return null
    const parsed = nums.map((part) => Number(part))
    if (parsed.some((n) => !Number.isInteger(n) || n < 0)) return null
    return parsed
  }
  const left = parts(a)
  const right = parts(b)
  if (!left || !right) return Number.NaN
  for (let i = 0; i < 3; i += 1) {
    if (left[i] !== right[i]) return left[i]! - right[i]!
  }
  return 0
}

export function assetNameFor(version: string, arch: string, entry: OsPackageEntry): string {
  return entry.assetTemplate.replace('{version}', version).replace('{arch}', arch)
}

/** The download URL we will request. Anything else in the release JSON is ignored. */
export function expectedDownloadUrl(tag: string, fileName: string, entry: OsPackageEntry): string {
  return `${entry.downloadPrefix}${tag}/${fileName}`
}

export function isAllowedDownloadUrl(url: string, tag: string, fileName: string, entry: OsPackageEntry): boolean {
  const repo = githubRepo(entry.repo)
  if (repo === null) return false
  let parsed: URL
  try {
    parsed = new URL(url)
  } catch {
    return false
  }
  if (parsed.protocol !== 'https:' || parsed.username !== '' || parsed.password !== '') return false
  if (parsed.hostname !== 'github.com') return false
  if (parsed.search !== '' || parsed.hash !== '') return false
  return parsed.pathname === `/${repo}/releases/download/${tag}/${fileName}`
}

/** GitHub's release CDN. The URL we chose is still the github.com download URL. */
const REDIRECT_HOSTS = new Set([
  'release-assets.githubusercontent.com',
  'objects.githubusercontent.com',
  'github-releases.githubusercontent.com',
])

export function isAllowedDownloadRedirect(url: string): boolean {
  let parsed: URL
  try {
    parsed = new URL(url)
  } catch {
    return false
  }
  return parsed.protocol === 'https:' && parsed.username === '' && parsed.password === '' && REDIRECT_HOSTS.has(parsed.hostname)
}

interface GitHubAsset {
  name?: unknown
  browser_download_url?: unknown
  size?: unknown
}

/** Reads `releases/latest`. Rejects a tag, asset, or URL outside the registry row. */
export function parseLatestRelease(body: unknown, arch: string, entry: OsPackageEntry): ReleaseAsset | null {
  if (!MAC_ARCH.has(arch)) return null
  if (githubRepo(entry.repo) === null) return null
  if (typeof body !== 'object' || body === null) return null
  const record = body as { tag_name?: unknown; assets?: unknown }
  if (typeof record.tag_name !== 'string' || !Array.isArray(record.assets)) return null
  const version = releaseVersion(record.tag_name)
  if (version === null) return null
  const assetName = assetNameFor(version, arch, entry)
  const checksumName = entry.checksumFile
  const asset = findAsset(record.assets, assetName, record.tag_name, entry)
  const checksum = findAsset(record.assets, checksumName, record.tag_name, entry)
  if (!asset || asset.bytes <= 0 || !checksum) return null
  return {
    version,
    tag: record.tag_name,
    assetName,
    assetUrl: asset.url,
    checksumName,
    checksumUrl: checksum.url,
    bytes: asset.bytes,
  }
}

function findAsset(assets: unknown[], fileName: string, tag: string, entry: OsPackageEntry): { url: string; bytes: number } | null {
  for (const value of assets) {
    if (typeof value !== 'object' || value === null) continue
    const asset = value as GitHubAsset
    if (asset.name !== fileName || typeof asset.browser_download_url !== 'string') continue
    if (!isAllowedDownloadUrl(asset.browser_download_url, tag, fileName, entry)) return null
    if (typeof asset.size !== 'number' || !Number.isFinite(asset.size) || asset.size < 0) return null
    return { url: asset.browser_download_url, bytes: asset.size }
  }
  return null
}

/** One `SHA256SUMS` line for `assetName`: 64 hex digits, then two spaces or a space and `*`. */
export function checksumForAsset(text: string, assetName: string): string | null {
  for (const line of text.split('\n')) {
    const match = /^([0-9a-fA-F]{64}) (\*| )(.+)$/.exec(line.trim())
    if (match?.[3] === assetName) return match[1]!.toLowerCase()
  }
  return null
}
