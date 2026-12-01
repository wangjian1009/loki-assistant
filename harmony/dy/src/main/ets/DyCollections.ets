import { util } from '@kit.ArkTS'
import { fileIo } from '@kit.CoreFileKit'
import { DyVideo } from 'liblokiworkspace.so'
import { stat, writeDyFile } from './DyFiles'

export type DyCollectionKind = 'keyword' | 'author'

export interface DyCollection {
  version: number
  id: string
  kind: DyCollectionKind
  name: string
  items: DyVideo[]
  downloaded_ids: string[]
  position?: string
  next_page?: number
  updated_at: number
}

export function mergeDyVideos(previous: DyVideo[], incoming: DyVideo[]): DyVideo[] {
  const videos = new Map<string, DyVideo>()
  for (const video of previous) videos.set(video.id, video)
  for (const video of incoming) videos.set(video.id, video)
  return Array.from(videos.values())
}

export class DyCollections {
  private readonly directory: string
  private readonly entries: Map<string, DyCollection> = new Map()
  private downloads: Set<string> = new Set()
  readonly hasUnreadableEntries: boolean

  constructor(filesDir: string) {
    this.directory = filesDir + '/dy/collections'
    let unreadable = false
    const files = stat(this.directory)?.isDirectory() ? fileIo.listFileSync(this.directory) : []
    for (const file of files) {
      if (!/^[\da-f-]{36}\.json$/.test(file)) continue
      try {
        const entry = JSON.parse(fileIo.readTextSync(this.directory + '/' + file)) as DyCollection
        if (entry.version !== 1 || file !== entry.id + '.json' ||
          (entry.kind !== 'keyword' && entry.kind !== 'author') || typeof entry.name !== 'string' ||
          !Array.isArray(entry.items) || !entry.items.every(item => !!item && /^\d+$/.test(item.id) &&
            typeof item.title === 'string') || !Array.isArray(entry.downloaded_ids)) {
          throw new Error('集合格式无效')
        }
        this.entries.set(entry.id, entry)
      } catch (_) {
        unreadable = true
      }
    }
    this.hasUnreadableEntries = unreadable
  }

  list(): DyCollection[] {
    return Array.from(this.entries.values()).sort((a, b) => b.updated_at - a.updated_at)
  }

  get(id: string): DyCollection | undefined {
    return this.entries.get(id)
  }

  videoIds(): Set<string> {
    const ids = new Set<string>()
    for (const entry of this.entries.values()) {
      entry.items.forEach(video => { ids.add(video.id) })
    }
    return ids
  }

  find(kind: DyCollectionKind, name: string): DyCollection | undefined {
    return Array.from(this.entries.values()).find(entry => entry.kind === kind && entry.name === name)
  }

  favorite(kind: DyCollectionKind, name: string, videos: DyVideo[], nextPage?: number,
    position?: string): DyCollection {
    const existing = this.find(kind, name)
    const items = mergeDyVideos(existing?.items ?? [], videos)
    const entry: DyCollection = { version: 1, id: existing?.id ?? util.generateRandomUUID(), kind, name, items,
      downloaded_ids: this.downloadedIds(items), position: position ?? existing?.position,
      next_page: nextPage ?? existing?.next_page, updated_at: Date.now() }
    this.write(entry)
    return entry
  }

  unfavorite(id: string): void {
    if (!this.entries.has(id)) return
    const path = this.directory + '/' + id + '.json'
    if (stat(path)) fileIo.unlinkSync(path)
    this.entries.delete(id)
  }

  authorVideos(name: string, visible: DyVideo[]): DyVideo[] {
    let matches = visible.filter(video => video.author?.trim() === name)
    for (const entry of this.entries.values()) {
      matches = mergeDyVideos(matches, entry.items.filter(item => item.author?.trim() === name))
    }
    return matches
  }

  rememberPosition(id: string, videoId: string): void {
    const entry = this.entries.get(id)
    if (!entry || entry.position === videoId || !entry.items.some(video => video.id === videoId)) return
    this.updateProgress(entry, videoId, entry.downloaded_ids)
  }

  syncDownloads(ids: string[]): void {
    this.downloads = new Set(ids)
    for (const entry of this.entries.values()) {
      const downloaded = this.downloadedIds(entry.items)
      if (downloaded.length !== entry.downloaded_ids.length ||
        downloaded.some((id, index) => id !== entry.downloaded_ids[index])) {
        this.updateProgress(entry, entry.position, downloaded)
      }
    }
  }

  private downloadedIds(items: DyVideo[]): string[] {
    return items.filter(video => this.downloads.has(video.id)).map(video => video.id)
  }

  private updateProgress(entry: DyCollection, position: string | undefined, downloaded: string[]): void {
    this.write({ version: entry.version, id: entry.id, kind: entry.kind, name: entry.name, items: entry.items,
      downloaded_ids: downloaded, position, next_page: entry.next_page, updated_at: entry.updated_at })
  }

  private write(entry: DyCollection): void {
    if (!stat(this.directory)) fileIo.mkdirSync(this.directory, true)
    writeDyFile(this.directory + '/' + entry.id + '.json', JSON.stringify(entry))
    this.entries.set(entry.id, entry)
  }
}

let collections: DyCollections | undefined

export function dyCollections(filesDir: string): DyCollections {
  collections ??= new DyCollections(filesDir)
  return collections
}
