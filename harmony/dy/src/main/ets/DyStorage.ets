import { BusinessError } from '@kit.BasicServicesKit'
import { fileIo } from '@kit.CoreFileKit'
import { image } from '@kit.ImageKit'
import { media } from '@kit.MediaKit'
import { DyVideo } from 'liblokiworkspace.so'

const CACHE_TTL_MS: number = 30 * 60 * 1000

interface DyInfo {
  id: string
  title: string
  author: string | null
  duration_seconds: number | null
  cached_at?: number
  downloaded_at?: number
}

export interface DyLocalVideo {
  video: DyVideo
  path: string
  thumbnailPath?: string
  downloadedAt: number
  kept: boolean
}

export interface DyPendingVideo {
  id: string
  directory: string
  path: string
}

function stat(path: string): fileIo.Stat | undefined {
  try {
    return fileIo.lstatSync(path)
  } catch (error) {
    if ((error as BusinessError).code === 13900002) return undefined
    throw new Error('无法读取视频文件')
  }
}

function removeEntry(directory: string): void {
  if (!stat(directory)?.isDirectory()) return
  for (const name of fileIo.listFileSync(directory)) {
    fileIo.unlinkSync(directory + '/' + name)
  }
  fileIo.rmdirSync(directory)
}

function writeCacheFile(path: string, content: string | ArrayBuffer): void {
  const temporary = path + '.tmp'
  try {
    const file = fileIo.openSync(temporary, fileIo.OpenMode.CREATE | fileIo.OpenMode.WRITE_ONLY
      | fileIo.OpenMode.TRUNC)
    try {
      const written = fileIo.writeSync(file.fd, content)
      if (typeof content !== 'string' && written !== content.byteLength) throw new Error('封面写入不完整')
    } finally {
      fileIo.closeSync(file)
    }
    fileIo.renameSync(temporary, path)
  } finally {
    if (stat(temporary)) fileIo.unlinkSync(temporary)
  }
}

async function writeThumbnail(video: string, destination: string, cover?: image.PixelMap): Promise<void> {
  let extracted: image.PixelMap | undefined
  let input: fileIo.File | undefined
  let generator: media.AVImageGenerator | undefined
  let packer: image.ImagePacker | undefined
  let output: fileIo.File | undefined
  try {
    if (!cover) {
      input = fileIo.openSync(video, fileIo.OpenMode.READ_ONLY)
      generator = await media.createAVImageGenerator()
      generator.fdSrc = { fd: input.fd }
      extracted = await generator.fetchFrameByTime(0, media.AVImageQueryOptions.AV_IMAGE_QUERY_CLOSEST_SYNC,
        { width: 360 })
    }
    const frame = cover ?? extracted
    if (!frame) return
    packer = image.createImagePacker()
    output = fileIo.openSync(destination, fileIo.OpenMode.CREATE | fileIo.OpenMode.WRITE_ONLY)
    await packer.packToFile(frame, output.fd, { format: 'image/jpeg', quality: 85 })
  } finally {
    if (output) fileIo.closeSync(output)
    await packer?.release()
    await extracted?.release()
    await generator?.release()
    if (input) fileIo.closeSync(input)
  }
}

export class DyStorage {
  private readonly root: string
  private readonly cache: string
  private readonly data: string
  private readonly pending: Set<string> = new Set()
  private readonly listeners: Set<() => void> = new Set()
  private nextStage: number = 0
  private timer: number = -1

  constructor(filesDir: string) {
    this.root = filesDir + '/dy'
    this.cache = this.root + '/cache'
    this.data = this.root + '/data'
  }

  observe(listener: () => void): () => void {
    this.listeners.add(listener)
    return () => { this.listeners.delete(listener) }
  }

  cacheSearchResults(videos: DyVideo[]): void {
    const now = Date.now()
    this.collect(now)
    for (const video of videos) {
      if (!/^\d+$/.test(video.id)) continue
      try {
        const directory = this.cacheDirectory(video.id)
        const previous = this.readInfo(directory, video.id)
        const info: DyInfo = { id: video.id, title: video.title, author: video.author,
          duration_seconds: video.duration_seconds, cached_at: now, downloaded_at: previous?.downloaded_at }
        writeCacheFile(directory + '/info.json', JSON.stringify(info))
      } catch (_) {
        // 缓存写入失败时，搜索结果仍可显示。
      }
    }
    this.collect(now)
  }

  cacheThumbnail(id: string, content: ArrayBuffer): void {
    if (!/^\d+$/.test(id) || content.byteLength === 0) return
    const directory = this.cache + '/' + id
    if (this.readInfo(directory, id)) writeCacheFile(directory + '/thumbnail', content)
  }

  previewThumbnail(id: string, now: number = Date.now()): string | undefined {
    if (!/^\d+$/.test(id)) return undefined
    const saved = this.find(id, now)
    if (saved?.thumbnailPath) return saved.thumbnailPath
    const directory = this.cache + '/' + id
    const info = this.readInfo(directory, id)
    if (!info || this.infoDate(info) + CACHE_TTL_MS <= now) return undefined
    const path = directory + '/thumbnail'
    const entry = stat(path)
    return entry?.isFile() && entry.size > 0 && entry.mtime * 1000 + CACHE_TTL_MS > now ? path : undefined
  }

  searchCache(keyword: string): DyVideo[] {
    const now = Date.now()
    const query = keyword.toLowerCase()
    const results: DyInfo[] = []
    const ids = new Set<string>()
    for (const parent of [this.data, this.cache]) {
      if (!stat(parent)?.isDirectory()) continue
      for (const id of fileIo.listFileSync(parent)) {
        if (!/^\d+$/.test(id) || ids.has(id)) continue
        const info = this.readInfo(parent + '/' + id, id)
        if (!info || (parent === this.cache && this.infoDate(info) + CACHE_TTL_MS <= now)) continue
        ids.add(id)
        if (info.title.toLowerCase().includes(query) || info.author?.toLowerCase().includes(query)) results.push(info)
      }
    }
    return results.sort((first, second) => this.infoDate(second) - this.infoDate(first)).map(info => this.video(info))
  }

  begin(id: string): DyPendingVideo {
    if (!/^\d+$/.test(id)) throw new Error('视频 ID 无效')
    if (!stat(this.cache)) fileIo.mkdirSync(this.cache, true)
    const directory = this.cache + '/.pending-' + id + '-' + Date.now() + '-' + (++this.nextStage)
    fileIo.mkdirSync(directory)
    this.pending.add(directory)
    return { id, directory, path: directory + '/video.mp4' }
  }

  discard(stage: DyPendingVideo): void {
    if (!this.pending.delete(stage.directory)) return
    try {
      removeEntry(stage.directory)
    } catch (_) {
      this.collect()
    }
  }

  async complete(stage: DyPendingVideo, video: DyVideo, cover?: image.PixelMap): Promise<void> {
    const downloadedAt = Date.now()
    const destination = this.cache + '/' + stage.id
    try {
      const thumbnail = stage.directory + '/thumbnail.jpg'
      try {
        if (!this.previewThumbnail(stage.id)) await writeThumbnail(stage.path, thumbnail, cover)
      } catch (_) {
        if (stat(thumbnail)) fileIo.unlinkSync(thumbnail)
      }
      if (!this.pending.has(stage.directory)) return
      this.collect()
      if (this.find(stage.id)) return
      const directory = this.cacheDirectory(stage.id)
      if (stat(thumbnail)?.isFile()) fileIo.renameSync(thumbnail, directory + '/thumbnail.jpg')
      const previous = this.readInfo(directory, stage.id)
      const info: DyInfo = { id: stage.id, title: video.title, author: video.author,
        duration_seconds: video.duration_seconds, cached_at: previous?.cached_at, downloaded_at: downloadedAt }
      writeCacheFile(directory + '/info.json', JSON.stringify(info))
      fileIo.renameSync(stage.path, destination + '/video.mp4')
      this.collect()
      this.notify()
    } finally {
      this.discard(stage)
    }
  }

  keep(id: string): void {
    const entry = this.find(id)
    if (!entry) throw new Error('缓存已过期')
    if (entry.kept) return
    if (!stat(this.data)) fileIo.mkdirSync(this.data, true)
    fileIo.renameSync(this.cache + '/' + id, this.data + '/' + id)
    this.collect()
    this.notify()
  }

  find(id: string, now: number = Date.now()): DyLocalVideo | undefined {
    if (!/^\d+$/.test(id)) return undefined
    const kept = this.read(this.data, id, true)
    if (kept) return kept
    const cached = this.read(this.cache, id, false)
    if (cached && cached.downloadedAt + CACHE_TTL_MS > now) return cached
    return this.legacy(id)
  }

  list(now: number = Date.now()): DyLocalVideo[] {
    const ids = new Set<string>()
    if (stat(this.cache)) {
      fileIo.listFileSync(this.cache).forEach(name => { if (/^\d+$/.test(name)) ids.add(name) })
    }
    if (stat(this.data)) fileIo.listFileSync(this.data).forEach(name => { if (/^\d+$/.test(name)) ids.add(name) })
    if (stat(this.root)) fileIo.listFileSync(this.root).forEach(name => {
      if (/^\d+\.mp4$/.test(name)) ids.add(name.slice(0, -4))
    })
    const results: DyLocalVideo[] = []
    ids.forEach(id => {
      const entry = this.find(id, now)
      if (entry) results.push(entry)
    })
    return results.sort((first, second) => second.downloadedAt - first.downloadedAt)
  }

  collect(now: number = Date.now()): void {
    if (this.timer >= 0) clearTimeout(this.timer)
    this.timer = -1
    let next = Infinity
    let removed = false
    try {
      if (!stat(this.cache)) return
      for (const name of fileIo.listFileSync(this.cache)) {
        const directory = this.cache + '/' + name
        try {
          if (/^\.pending-\d+-\d+-\d+$/.test(name) && !this.pending.has(directory)) {
            removeEntry(directory)
          } else if (/^\d+$/.test(name)) {
            const info = this.readInfo(directory, name)
            const created = info ? this.infoDate(info) : (stat(directory)?.mtime ?? now / 1000) * 1000
            const deadline = created + CACHE_TTL_MS
            if (deadline <= now) {
              removeEntry(directory)
              removed = true
            } else {
              next = Math.min(next, deadline)
            }
          }
        } catch (_) {
          next = Math.min(next, now + 60_000)
        }
      }
    } catch (_) {
      next = now + 60_000
    }
    if (Number.isFinite(next)) {
      this.timer = setTimeout(() => { this.collect() }, Math.max(1, Math.min(next - now, CACHE_TTL_MS)))
    }
    if (removed) this.notify()
  }

  private read(parent: string, id: string, kept: boolean): DyLocalVideo | undefined {
    const directory = parent + '/' + id
    const path = directory + '/video.mp4'
    const video = stat(path)
    if (!video?.isFile() || video.size === 0) return undefined
    const info = this.readInfo(directory, id)
    if (!info?.downloaded_at || !Number.isSafeInteger(info.downloaded_at) || info.downloaded_at <= 0) return undefined
    const thumbnail = directory + '/thumbnail'
    const extracted = directory + '/thumbnail.jpg'
    return { video: this.video(info), path,
      thumbnailPath: stat(thumbnail)?.isFile() ? thumbnail : stat(extracted)?.isFile() ? extracted : undefined,
      kept, downloadedAt: info.downloaded_at }
  }

  private readInfo(directory: string, id: string): DyInfo | undefined {
    try {
      const info = JSON.parse(fileIo.readTextSync(directory + '/info.json')) as DyInfo
      return info.id === id && typeof info.title === 'string' && this.infoDate(info) > 0 ? info : undefined
    } catch (_) {
      return undefined
    }
  }

  private infoDate(info: DyInfo): number {
    const downloaded = info.downloaded_at ?? 0
    const cached = info.cached_at ?? 0
    if (Number.isSafeInteger(downloaded) && downloaded > 0) return downloaded
    return Number.isSafeInteger(cached) ? cached : 0
  }

  private video(info: DyInfo): DyVideo {
    return { id: info.id, title: info.title, author: info.author, duration_seconds: info.duration_seconds }
  }

  private cacheDirectory(id: string): string {
    const directory = this.cache + '/' + id
    if (!stat(directory)) fileIo.mkdirSync(directory, true)
    return directory
  }

  private legacy(id: string): DyLocalVideo | undefined {
    const path = this.root + '/' + id + '.mp4'
    const entry = stat(path)
    if (!entry?.isFile() || entry.size === 0) return undefined
    return { video: { id, title: '', author: null, duration_seconds: null },
      path, kept: true, downloadedAt: entry.mtime * 1000 }
  }

  private notify(): void {
    this.listeners.forEach(listener => listener())
  }
}

let storage: DyStorage | undefined

export function dyStorage(filesDir: string): DyStorage {
  if (!storage) storage = new DyStorage(filesDir)
  return storage
}
