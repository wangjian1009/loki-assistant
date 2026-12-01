import { util } from '@kit.ArkTS'
import { fileIo } from '@kit.CoreFileKit'
import { DyVideo } from 'liblokiworkspace.so'
import { ensureDirectory, removeFileIfPresent, stat, writeDyFile } from './DyFiles'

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
  last_opened_at?: number
}

export interface DyCollectionTag {
  id: string
  kind: DyCollectionKind
  name: string
  favorite: boolean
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
  private readonly favorites: Set<string> = new Set()
  private downloads: Set<string> = new Set()
  private lastOpenedAt: number = 0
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
          !Number.isFinite(entry.updated_at) ||
          !Array.isArray(entry.items) || !entry.items.every(item => !!item && /^\d+$/.test(item.id) &&
            typeof item.title === 'string') || !Array.isArray(entry.downloaded_ids)) {
          throw new Error('集合格式无效')
        }
        this.entries.set(entry.id, entry)
        this.favorites.add(entry.id)
        if (!Number.isFinite(entry.last_opened_at)) entry.last_opened_at = entry.updated_at
        this.lastOpenedAt = Math.max(this.lastOpenedAt, entry.last_opened_at ?? entry.updated_at)
      } catch (_) {
        unreadable = true
      }
    }
    this.hasUnreadableEntries = unreadable
  }

  tags(): DyCollectionTag[] {
    return Array.from(this.entries.values())
      .sort((a, b) => (b.last_opened_at ?? b.updated_at) - (a.last_opened_at ?? a.updated_at))
      .map((entry): DyCollectionTag => ({ id: entry.id, kind: entry.kind, name: entry.name,
        favorite: this.isFavorite(entry.id) }))
  }

  videoIds(): Set<string> {
    const ids = new Set<string>()
    for (const id of this.favorites) {
      this.entries.get(id)?.items.forEach(video => { ids.add(video.id) })
    }
    return ids
  }

  find(kind: DyCollectionKind, name: string): DyCollection | undefined {
    return Array.from(this.entries.values()).find(entry => entry.kind === kind && entry.name === name)
  }

  open(kind: DyCollectionKind, name: string): DyCollection {
    const entry: DyCollection = this.find(kind, name) ?? {
      version: 1, id: util.generateRandomUUID(), kind, name, items: [], downloaded_ids: [], updated_at: Date.now()
    }
    this.lastOpenedAt = Math.max(Date.now(), this.lastOpenedAt + 1)
    entry.last_opened_at = this.lastOpenedAt
    this.save(entry)
    return entry
  }

  isFavorite(id: string): boolean {
    return this.favorites.has(id)
  }

  favorite(id: string): void {
    const entry = this.entries.get(id)
    if (!entry || this.isFavorite(id)) return
    this.write(entry)
    this.favorites.add(id)
  }

  unfavorite(id: string): void {
    if (!this.isFavorite(id)) return
    const path = this.directory + '/' + id + '.json'
    removeFileIfPresent(path)
    this.favorites.delete(id)
  }

  rememberItems(id: string, items: DyVideo[], nextPage?: number): void {
    const entry = this.entries.get(id)
    if (!entry) return
    this.save({ version: entry.version, id, kind: entry.kind, name: entry.name, items,
      downloaded_ids: this.downloadedIds(items), position: entry.position,
      next_page: nextPage ?? entry.next_page, updated_at: Date.now(), last_opened_at: entry.last_opened_at })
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
    this.save({ version: entry.version, id: entry.id, kind: entry.kind, name: entry.name, items: entry.items,
      downloaded_ids: downloaded, position, next_page: entry.next_page, updated_at: entry.updated_at,
      last_opened_at: entry.last_opened_at })
  }

  private save(entry: DyCollection): void {
    if (this.isFavorite(entry.id)) this.write(entry)
    this.entries.set(entry.id, entry)
  }

  private write(entry: DyCollection): void {
    ensureDirectory(this.directory)
    writeDyFile(this.directory + '/' + entry.id + '.json', JSON.stringify(entry))
  }
}

let collections: DyCollections | undefined

export function dyCollections(filesDir: string): DyCollections {
  collections ??= new DyCollections(filesDir)
  return collections
}
