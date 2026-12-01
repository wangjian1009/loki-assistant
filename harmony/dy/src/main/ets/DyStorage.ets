import { fileIo } from '@kit.CoreFileKit'
import { image } from '@kit.ImageKit'
import { media } from '@kit.MediaKit'
import { DyVideo } from 'liblokiworkspace.so'
import { dyCollections } from './DyCollections'
import { directoryEntries, ensureDirectory, regularFile, removeFileIfPresent, stat, writeDyFile } from './DyFiles'

const CACHE_TTL_MS: number = 30 * 60 * 1000

interface DyInfo {
  id: string
  title: string
  author: string | null
  duration_seconds: number | null
  category?: string
  play_count?: number
  cached_at?: number
  downloaded_at?: number
  playback_at?: number
}

export interface DyLocalVideo {
  video: DyVideo
  path: string
  thumbnailPath?: string
  downloadedAt: number
}

export interface DyPendingVideo {
  id: string
  directory: string
  path: string
}

function removeEntry(directory: string): void {
  try {
    if (!stat(directory)?.isDirectory()) return
    for (const name of fileIo.listFileSync(directory)) {
      fileIo.unlinkSync(directory + '/' + name)
    }
    fileIo.rmdirSync(directory)
  } catch (_) {
    throw new Error('无法清理视频目录')
  }
}

async function writeThumbnail(video: string, destination: string): Promise<void> {
  let extracted: image.PixelMap | undefined
  let input: fileIo.File | undefined
  let generator: media.AVImageGenerator | undefined
  let packer: image.ImagePacker | undefined
  let output: fileIo.File | undefined
  try {
    input = fileIo.openSync(video, fileIo.OpenMode.READ_ONLY)
    generator = await media.createAVImageGenerator()
    generator.fdSrc = { fd: input.fd }
    extracted = await generator.fetchFrameByTime(0, media.AVImageQueryOptions.AV_IMAGE_QUERY_CLOSEST_SYNC,
      { width: 360 })
    if (!extracted) return
    packer = image.createImagePacker()
    output = fileIo.openSync(destination, fileIo.OpenMode.CREATE | fileIo.OpenMode.WRITE_ONLY)
    await packer.packToFile(extracted, output.fd, { format: 'image/jpeg', quality: 85 })
  } catch (_) {
    throw new Error('无法生成视频缩略图')
  } finally {
    await Promise.allSettled([packer?.release(), extracted?.release()])
    try {
      await generator?.release()
    } catch (_) {
      console.warn('无法释放视频缩略图生成器')
    }
    for (const file of [output, input]) {
      if (file) {
        try {
          fileIo.closeSync(file)
        } catch (_) {
          console.warn('无法关闭视频缩略图文件')
        }
      }
    }
  }
}

export class DyStorage {
  private readonly root: string
  private readonly cache: string
  private readonly data: string
  private readonly playing: Map<string, number> = new Map()
  private collectionVideos: Set<string> = new Set()
  private readonly viewedPreviews: Set<string> = new Set()
  private readonly pending: Set<string> = new Set()
  private readonly listeners: Set<() => void> = new Set()
  private nextStage: number = 0
  private timer: number = -1
  private cleanupAt: number = Infinity

  constructor(filesDir: string) {
    this.root = filesDir + '/dy'
    this.cache = this.root + '/cache'
    this.data = this.root + '/data'
    try {
      this.collectionVideos = dyCollections(filesDir).videoIds()
    } catch (_) {
      // 打开 Dy 时会重新尝试读取集合。
    }
    this.recoverDownloads()
  }

  beginPlayback(video: DyVideo): string {
    if (!/^\d+$/.test(video.id)) throw new Error('视频 ID 无效')
    this.collect()
    const directory = this.cacheDirectory(video.id)
    const playback = directory + '/playback'
    ensureDirectory(playback)
    const old = this.readInfo(directory, video.id)
    const now = Date.now()
    const info: DyInfo = { id: video.id, title: video.title, author: video.author,
      duration_seconds: video.duration_seconds, category: video.category ?? old?.category,
      play_count: video.play_count ?? old?.play_count,
      cached_at: old?.cached_at ?? now, playback_at: now }
    writeDyFile(directory + '/info.json', JSON.stringify(info))
    this.playing.set(video.id, (this.playing.get(video.id) ?? 0) + 1)
    return playback
  }

  endPlayback(id: string): void {
    const count = this.playing.get(id) ?? 0
    if (count === 0) return
    if (count > 1) {
      this.playing.set(id, count - 1)
      return
    }
    this.playing.delete(id)
    const directory = this.cache + '/' + id
    try {
      const info = this.readInfo(directory, id)
      if (info) {
        info.playback_at = Date.now()
        writeDyFile(directory + '/info.json', JSON.stringify(info))
      }
    } finally {
      this.collect()
    }
  }

  deleteDownload(id: string): void {
    if (!/^\d+$/.test(id)) return
    const path = this.root + '/' + id + '.mp4'
    if (regularFile(path)) removeFileIfPresent(path)
    removeEntry(this.data + '/' + id)
    this.notify()
  }

  private recoverDownloads(): void {
    try {
      if (stat(this.data)?.isDirectory()) {
        for (const name of fileIo.listFileSync(this.data)) {
          if (/^\.pending-\d+-\d+-\d+$/.test(name)) removeEntry(this.data + '/' + name)
        }
      }
      if (!stat(this.cache)?.isDirectory()) return
      for (const id of fileIo.listFileSync(this.cache)) {
        if (!/^\d+$/.test(id) || !this.read(this.cache, id)) continue
        if (!stat(this.data)) fileIo.mkdirSync(this.data, true)
        if (!stat(this.data + '/' + id)) fileIo.renameSync(this.cache + '/' + id, this.data + '/' + id)
      }
    } catch (_) {
      // 下次启动时仍可重试迁移。
    }
  }

  observe(listener: () => void): () => void {
    this.listeners.add(listener)
    return () => { this.listeners.delete(listener) }
  }

  setCollectionVideos(ids: Set<string>): void {
    const released = Array.from(this.collectionVideos).some(id => !ids.has(id) && !this.viewedPreviews.has(id))
    this.collectionVideos = ids
    if (released) this.collect()
  }

  retainViewedPreviews(ids: string[]): void {
    ids.forEach(id => { this.viewedPreviews.add(id) })
  }

  private retainsPreview(id: string): boolean {
    return this.collectionVideos.has(id) || this.viewedPreviews.has(id)
  }

  cacheSearchResults(videos: DyVideo[]): void {
    const now = Date.now()
    this.collect(now)
    for (const video of videos) {
      if (!/^\d+$/.test(video.id)) continue
      try {
        this.cacheVideoInfo(video, now)
      } catch (_) {
        // 缓存写入失败时，搜索结果仍可显示。
      }
    }
    this.collect(now)
  }

  private cacheVideoInfo(video: DyVideo, now: number): void {
    const directory = this.cacheDirectory(video.id)
    const previous = this.readInfo(directory, video.id)
    const info: DyInfo = { id: video.id, title: video.title, author: video.author,
      duration_seconds: video.duration_seconds, category: video.category ?? previous?.category,
      play_count: video.play_count ?? previous?.play_count,
      cached_at: now, playback_at: previous?.playback_at }
    writeDyFile(directory + '/info.json', JSON.stringify(info))
  }

  cacheThumbnail(video: DyVideo, content: ArrayBuffer): string | undefined {
    if (!/^\d+$/.test(video.id) || content.byteLength === 0) return
    const directory = this.cache + '/' + video.id
    const now = Date.now()
    if (!this.readInfo(directory, video.id)) this.cacheVideoInfo(video, now)
    const path = directory + '/thumbnail'
    writeDyFile(path, content)
    if (!this.retainsPreview(video.id)) this.scheduleCleanup(now + CACHE_TTL_MS, now)
    return path
  }

  previewThumbnail(id: string, now: number = Date.now()): string | undefined {
    if (!/^\d+$/.test(id)) return undefined
    const path = this.cache + '/' + id + '/thumbnail'
    const entry = regularFile(path)
    if (entry && entry.size > 0 &&
      (this.retainsPreview(id) || entry.mtime * 1000 + CACHE_TTL_MS > now)) return path
    return this.find(id)?.thumbnailPath
  }

  searchCache(keyword: string): DyVideo[] {
    const now = Date.now()
    const query = keyword.toLowerCase()
    const results: DyInfo[] = []
    const ids = new Set<string>()
    for (const parent of [this.data, this.cache]) {
      for (const id of directoryEntries(parent)) {
        if (!/^\d+$/.test(id) || ids.has(id)) continue
        const info = this.readInfo(parent + '/' + id, id)
        if (!info || (parent === this.cache && !this.retainsPreview(id) && this.infoDate(info) + CACHE_TTL_MS <= now)) continue
        ids.add(id)
        if (info.title.toLowerCase().includes(query) || info.author?.toLowerCase().includes(query)) results.push(info)
      }
    }
    return results.sort((first, second) => this.infoDate(second) - this.infoDate(first)).map(info => this.video(info))
  }

  begin(id: string): DyPendingVideo {
    if (!/^\d+$/.test(id)) throw new Error('视频 ID 无效')
    ensureDirectory(this.data)
    const directory = this.data + '/.pending-' + id + '-' + Date.now() + '-' + (++this.nextStage)
    try {
      fileIo.mkdirSync(directory)
    } catch (_) {
      throw new Error('无法创建视频下载目录')
    }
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

  async complete(stage: DyPendingVideo, video: DyVideo): Promise<void> {
    try {
      const cached = this.previewThumbnail(stage.id)
      const thumbnail = stage.directory + '/thumbnail.jpg'
      try {
        if (cached) fileIo.copyFileSync(cached, stage.directory + '/thumbnail')
        else await writeThumbnail(stage.path, thumbnail)
      } catch (_) {
        removeFileIfPresent(thumbnail)
      }
      if (!this.pending.has(stage.directory) || this.find(stage.id)) return
      const info: DyInfo = { id: stage.id, title: video.title, author: video.author,
        duration_seconds: video.duration_seconds, category: video.category, play_count: video.play_count,
        downloaded_at: Date.now() }
      writeDyFile(stage.directory + '/info.json', JSON.stringify(info))
      fileIo.renameSync(stage.directory, this.data + '/' + stage.id)
      this.notify()
    } catch (error) {
      throw new Error((error as Error).message || '无法保存下载的视频')
    } finally {
      this.discard(stage)
    }
  }

  find(id: string): DyLocalVideo | undefined {
    if (!/^\d+$/.test(id)) return undefined
    return this.read(this.data, id) ?? this.legacy(id)
  }

  list(): DyLocalVideo[] {
    const ids = new Set<string>()
    directoryEntries(this.data).forEach(name => { if (/^\d+$/.test(name)) ids.add(name) })
    directoryEntries(this.root).forEach(name => {
      if (/^\d+\.mp4$/.test(name)) ids.add(name.slice(0, -4))
    })
    const results: DyLocalVideo[] = []
    ids.forEach(id => {
      const entry = this.find(id)
      if (entry) results.push(entry)
    })
    return results.sort((first, second) => second.downloadedAt - first.downloadedAt)
  }

  collect(now: number = Date.now()): void {
    if (this.timer >= 0) clearTimeout(this.timer)
    this.timer = -1
    this.cleanupAt = Infinity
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
            const retained = this.retainsPreview(name)
            let previewDeadline = 0
            if (!retained) {
              const path = directory + '/thumbnail'
              const preview = stat(path)
              if (preview?.isFile()) {
                previewDeadline = preview.mtime * 1000 + CACHE_TTL_MS
                if (previewDeadline <= now) fileIo.unlinkSync(path)
                else next = Math.min(next, previewDeadline)
              }
            }
            if (this.playing.has(name)) continue
            const info = this.readInfo(directory, name)
            const modified = (stat(directory)?.mtime ?? now / 1000) * 1000
            const playback = directory + '/playback'
            const blocks = stat(playback)
            let playbackDeadline = 0
            if (blocks?.isDirectory()) {
              playbackDeadline = Math.max(info?.playback_at ?? 0, blocks.mtime * 1000) + CACHE_TTL_MS
              if (playbackDeadline <= now) removeEntry(playback)
              else next = Math.min(next, playbackDeadline)
            }
            if (retained) continue
            const metadataDeadline = (info ? this.infoDate(info) : modified) + CACHE_TTL_MS
            const deadline = Math.max(metadataDeadline, playbackDeadline, previewDeadline)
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
    this.scheduleCleanup(next, now)
    if (removed) this.notify()
  }

  private scheduleCleanup(deadline: number, now: number): void {
    if (deadline >= this.cleanupAt) return
    if (this.timer >= 0) clearTimeout(this.timer)
    this.cleanupAt = deadline
    this.timer = setTimeout(() => { this.collect() }, Math.max(1, Math.min(deadline - now, CACHE_TTL_MS)))
  }

  private read(parent: string, id: string): DyLocalVideo | undefined {
    const directory = parent + '/' + id
    const path = directory + '/video.mp4'
    const video = regularFile(path)
    if (!video || video.size === 0) return undefined
    const info = this.readInfo(directory, id)
    if (!info?.downloaded_at || !Number.isSafeInteger(info.downloaded_at) || info.downloaded_at <= 0) return undefined
    const thumbnail = directory + '/thumbnail'
    const extracted = directory + '/thumbnail.jpg'
    return { video: this.video(info), path,
      thumbnailPath: regularFile(thumbnail) ? thumbnail : regularFile(extracted) ? extracted : undefined,
      downloadedAt: info.downloaded_at }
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
    return Math.max(cached, info.playback_at ?? 0)
  }

  private video(info: DyInfo): DyVideo {
    return { id: info.id, title: info.title, author: info.author, duration_seconds: info.duration_seconds,
      category: info.category, play_count: info.play_count }
  }

  private cacheDirectory(id: string): string {
    const directory = this.cache + '/' + id
    ensureDirectory(directory)
    return directory
  }

  private legacy(id: string): DyLocalVideo | undefined {
    const path = this.root + '/' + id + '.mp4'
    const entry = regularFile(path)
    if (!entry || entry.size === 0) return undefined
    return { video: { id, title: '', author: null, duration_seconds: null },
      path, downloadedAt: entry.mtime * 1000 }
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
