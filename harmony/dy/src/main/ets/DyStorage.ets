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
  downloaded_at: number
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
        await writeThumbnail(stage.path, thumbnail, cover)
      } catch (_) {
        if (stat(thumbnail)) fileIo.unlinkSync(thumbnail)
      }
      if (!this.pending.has(stage.directory)) return
      this.collect()
      if (this.find(stage.id)) return
      const info: DyInfo = { id: stage.id, title: video.title, author: video.author,
        duration_seconds: video.duration_seconds, downloaded_at: downloadedAt }
      const output = fileIo.openSync(stage.directory + '/info.json', fileIo.OpenMode.CREATE | fileIo.OpenMode.WRITE_ONLY)
      try {
        fileIo.writeSync(output.fd, JSON.stringify(info))
      } finally {
        fileIo.closeSync(output)
      }
      fileIo.renameSync(stage.directory, destination)
      this.pending.delete(stage.directory)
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

  private listLocations(cached: boolean, now: number): DyLocalVideo[] {
    const ids = new Set<string>()
    if (cached && stat(this.cache)) {
      fileIo.listFileSync(this.cache).forEach(name => { if (/^\d+$/.test(name)) ids.add(name) })
    }
    if (stat(this.data)) fileIo.listFileSync(this.data).forEach(name => { if (/^\d+$/.test(name)) ids.add(name) })
    if (stat(this.root)) fileIo.listFileSync(this.root).forEach(name => {
      if (/^\d+\.mp4$/.test(name)) ids.add(name.slice(0, -4))
    })
    const results: DyLocalVideo[] = []
    ids.forEach(id => {
      const entry = cached ? this.find(id, now) : this.read(this.data, id, true) ?? this.legacy(id)
      if (entry) results.push(entry)
    })
    return results.sort((first, second) => second.downloadedAt - first.downloadedAt)
  }

  list(now: number = Date.now()): DyLocalVideo[] {
    return this.listLocations(true, now)
  }

  listKept(): DyLocalVideo[] {
    return this.listLocations(false, Date.now())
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
            const saved = this.read(this.cache, name, false)
            const created = saved?.downloadedAt ?? (stat(directory)?.mtime ?? now / 1000) * 1000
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
    const infoPath = directory + '/info.json'
    const video = stat(path)
    if (!video?.isFile() || video.size === 0 || !stat(infoPath)?.isFile()) return undefined
    try {
      const info = JSON.parse(fileIo.readTextSync(infoPath)) as DyInfo
      if (info.id !== id || typeof info.title !== 'string' ||
        !Number.isSafeInteger(info.downloaded_at) || info.downloaded_at <= 0) return undefined
      const thumbnail = directory + '/thumbnail.jpg'
      return { video: { id, title: info.title, author: info.author, duration_seconds: info.duration_seconds,
        thumbnail_url: null }, path, thumbnailPath: stat(thumbnail)?.isFile() ? thumbnail : undefined,
        kept, downloadedAt: info.downloaded_at }
    } catch (_) {
      return undefined
    }
  }

  private legacy(id: string): DyLocalVideo | undefined {
    const path = this.root + '/' + id + '.mp4'
    const entry = stat(path)
    if (!entry?.isFile() || entry.size === 0) return undefined
    return { video: { id, title: '', author: null, duration_seconds: null, thumbnail_url: null },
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
