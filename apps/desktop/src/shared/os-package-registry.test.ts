import { describe, expect, it } from 'vitest'
import {
  checksumForAsset,
  isAllowedDownloadUrl,
  isRegisteredOsPackage,
  osPackageEntry,
  parseLatestRelease,
  type OsPackageEntry,
  type OsPackageRegistry,
  type OsPackageRow,
} from './os-package-registry'

function registeredSin90(): OsPackageEntry {
  const entry = osPackageEntry('sin90')
  if (entry === null) throw new Error('sin90 is not registered')
  return entry
}

const sin90 = registeredSin90()

const TAG = 'v0.5.2'
const ASSET = 'sin90-0.5.2-macos-arm64.tar.gz'
const URL = `${sin90.downloadPrefix}${TAG}/${ASSET}`
const SUMS = `${sin90.downloadPrefix}${TAG}/SHA256SUMS`

const DEMO: OsPackageRow = {
  name: 'Demo',
  repo: 'example-org/DemoOS',
  assetTemplate: 'demo-{version}-macos-{arch}.tar.gz',
  checksumFile: 'SHA256SUMS',
}

function withDemo(): OsPackageRegistry {
  return { sin90: { name: sin90.name, repo: sin90.repo, assetTemplate: sin90.assetTemplate, checksumFile: sin90.checksumFile }, demo: DEMO }
}

function release(assetUrl = URL, sumsUrl = SUMS, tag = TAG) {
  return {
    tag_name: tag,
    assets: [
      { name: ASSET, browser_download_url: assetUrl, size: 1200 },
      { name: 'SHA256SUMS', browser_download_url: sumsUrl, size: 80 },
      { name: 'sin90-0.5.2-macos-x64.tar.gz', browser_download_url: `${sin90.downloadPrefix}${tag}/sin90-0.5.2-macos-x64.tar.gz`, size: 1100 },
    ],
  }
}

describe('os package registry', () => {
  it('registers only sin90', () => {
    expect(isRegisteredOsPackage('sin90')).toBe(true)
    expect(isRegisteredOsPackage('cos72')).toBe(false)
    expect(isRegisteredOsPackage('Sin90')).toBe(false)
    expect(osPackageEntry('sin90')).toMatchObject({
      repo: 'iDoris-ai/Sin90',
      releaseApi: 'https://api.github.com/repos/iDoris-ai/Sin90/releases/latest',
      downloadPrefix: 'https://github.com/iDoris-ai/Sin90/releases/download/',
    })
  })

  it('accepts a vX.Y.Z asset whose URL is the Sin90 download prefix', () => {
    expect(parseLatestRelease(release(), 'arm64', sin90)).toMatchObject({ version: '0.5.2', assetUrl: URL, bytes: 1200 })
  })

  it.each([
    'https://evil.example/sin90.tar.gz',
    'https://github.com.evil/iDoris-ai/Sin90/releases/download/v0.5.2/sin90-0.5.2-macos-arm64.tar.gz',
    'https://user:pass@github.com/iDoris-ai/Sin90/releases/download/v0.5.2/sin90-0.5.2-macos-arm64.tar.gz',
    'http://github.com/iDoris-ai/Sin90/releases/download/v0.5.2/sin90-0.5.2-macos-arm64.tar.gz',
    `${URL}?redirect=https://evil.example`,
    'https://github.com/other/Sin90/releases/download/v0.5.2/sin90-0.5.2-macos-arm64.tar.gz',
    'https://github.com/example-org/DemoOS/releases/download/v0.5.2/sin90-0.5.2-macos-arm64.tar.gz',
  ])('rejects a download URL outside the prefix: %s', (assetUrl) => {
    expect(isAllowedDownloadUrl(assetUrl, TAG, ASSET, sin90)).toBe(false)
    expect(parseLatestRelease(release(assetUrl), 'arm64', sin90)).toBeNull()
  })

  it('rejects a tag that is not vX.Y.Z', () => {
    expect(parseLatestRelease(release(URL, SUMS, 'v0.5.2-rc.1'), 'arm64', sin90)).toBeNull()
    expect(parseLatestRelease(release(URL, SUMS, '0.5.2'), 'arm64', sin90)).toBeNull()
  })

  it('reads the SHA256SUMS line for the asset', () => {
    const hash = 'a'.repeat(64)
    expect(checksumForAsset(`${hash}  ${ASSET}\n${'b'.repeat(64)} *other\n`, ASSET)).toBe(hash)
    expect(checksumForAsset(`${hash} *${ASSET}\n`, ASSET)).toBe(hash)
    expect(checksumForAsset(`${hash}  other\n`, ASSET)).toBeNull()
  })

  it('follows an injected second row and still rejects unknown ids and other repos', () => {
    const registry = withDemo()
    const demo = osPackageEntry('demo', registry)
    expect(demo).toMatchObject({
      id: 'demo',
      repo: 'example-org/DemoOS',
      releaseApi: 'https://api.github.com/repos/example-org/DemoOS/releases/latest',
      downloadPrefix: 'https://github.com/example-org/DemoOS/releases/download/',
      assetTemplate: 'demo-{version}-macos-{arch}.tar.gz',
    })
    expect(osPackageEntry('demo')).toBeNull()
    expect(osPackageEntry('cos72', registry)).toBeNull()
    expect(osPackageEntry('nope', registry)).toBeNull()

    const tag = 'v1.2.3'
    const asset = 'demo-1.2.3-macos-arm64.tar.gz'
    const assetUrl = `${demo!.downloadPrefix}${tag}/${asset}`
    const sumsUrl = `${demo!.downloadPrefix}${tag}/SHA256SUMS`
    expect(parseLatestRelease({
      tag_name: tag,
      assets: [
        { name: asset, browser_download_url: assetUrl, size: 50 },
        { name: 'SHA256SUMS', browser_download_url: sumsUrl, size: 40 },
      ],
    }, 'arm64', demo!)).toMatchObject({ version: '1.2.3', assetUrl, checksumUrl: sumsUrl, bytes: 50 })
    expect(isAllowedDownloadUrl(assetUrl, tag, asset, demo!)).toBe(true)
    expect(isAllowedDownloadUrl(URL, tag, asset, demo!)).toBe(false)
    expect(isAllowedDownloadUrl(assetUrl, TAG, ASSET, sin90)).toBe(false)
    expect(parseLatestRelease({
      tag_name: tag,
      assets: [
        { name: asset, browser_download_url: URL, size: 50 },
        { name: 'SHA256SUMS', browser_download_url: sumsUrl, size: 40 },
      ],
    }, 'arm64', demo!)).toBeNull()
  })
})
