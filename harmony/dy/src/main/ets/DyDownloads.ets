import { common } from '@kit.AbilityKit'
import { preferences } from '@kit.ArkData'
import { image } from '@kit.ImageKit'
import { Download, DownloadError, DownloadHandle, DownloadedFile, Dy, DyDownloadTicket, DyVideo } from
  'liblokiworkspace.so'
import { DyPendingVideo, DyStorage } from './DyStorage'
import { dyTransferScheduler } from './DyTransferScheduler'

export type DyDownloadStatus = 'queued' | 'starting' | 'downloading' | 'saving' | 'completed' | 'failed'

export interface DyDownloadTask {
  video: DyVideo
  endpoint: string
  status: DyDownloadStatus
  received: number
  total?: number
  error?: string
}

interface DownloadConnection {
  endpoint: string
  dy: Dy
  downloader: Download
}

interface DownloadQueueState {
  tasks: DyDownloadTask[]
  storageError: string
}

function errorMessage(error: DownloadError): string {
  if (error.kind !== 'file') return error.message
  if (error.reason === 'destination_exists') return '视频文件已存在'
  if (error.reason === 'open_failed') return '无法在手机上创建视频文件'
  if (error.reason === 'write_failed') return '写入手机失败，请检查可用空间'
  return '无法完成手机文件保存'
}

function withStatus(task: DyDownloadTask, status: DyDownloadStatus, received: number = task.received,
  total?: number, error?: string): DyDownloadTask {
  return { video: task.video, endpoint: task.endpoint, status, received, total, error }
}

export function downloadSize(bytes: number): string {
  return (bytes / 1048576).toFixed(1) + ' MB'
}

export class DyDownloads {
  private readonly listeners: Set<(state: DownloadQueueState) => void> = new Set()
  private readonly covers: Map<string, image.PixelMap> = new Map()
  private readonly storage: DyStorage
  private readonly store: preferences.Preferences
  private tasks: DyDownloadTask[] = []
  private storageError: string = ''
  private connection?: DownloadConnection
  private selectedEndpoint: string = ''
  private active: boolean = false
  private handle?: DownloadHandle

  constructor(context: common.UIAbilityContext, storage: DyStorage) {
    this.storage = storage
    this.store = preferences.getPreferencesSync(context, { name: 'dy_download_queue' })
    try {
      const saved = JSON.parse(this.store.getSync('tasks', '[]') as string) as DyDownloadTask[]
      if (!Array.isArray(saved)) throw new Error('下载记录格式不正确')
      this.tasks = saved.filter(task => !!task.video && /^\d+$/.test(task.video.id) && !!task.endpoint).map(task => {
        if (task.status === 'queued' || task.status === 'failed' || task.status === 'completed') return task
        let completed = false
        try {
          completed = !!this.storage.find(task.video.id)
        } catch (_) {}
        return completed ? withStatus(task, 'completed')
          : withStatus(task, 'failed', 0, undefined, '上次下载已中断，点击重试')
      })
    } catch (_) {
      this.storageError = '无法读取下载记录'
    }
    dyTransferScheduler.onPlaybackEnded(() => { this.runNext() })
  }

  observe(listener: (state: DownloadQueueState) => void): () => void {
    this.listeners.add(listener)
    listener({ tasks: this.tasks, storageError: this.storageError })
    return () => { this.listeners.delete(listener) }
  }

  connect(endpoint: string, dy: Dy, downloader: Download): void {
    this.selectedEndpoint = endpoint
    this.connection = { endpoint, dy, downloader }
    this.runNext()
  }

  disconnect(endpoint: string = this.selectedEndpoint): void {
    this.selectedEndpoint = endpoint
    this.connection = undefined
  }

  enqueue(video: DyVideo, endpoint: string, cover?: image.PixelMap): void {
    if (!endpoint || !/^\d+$/.test(video.id)) return
    const existing = this.tasks.find(task => task.video.id === video.id)
    if (existing && existing.status !== 'completed' && existing.status !== 'failed') return
    if (cover) this.covers.set(video.id, cover)
    this.tasks = [...this.tasks.filter(task => task.video.id !== video.id),
      { video, endpoint, status: 'queued', received: 0 }]
    this.publish(true)
    this.runNext()
  }

  retry(task: DyDownloadTask): void {
    if (task.status === 'failed') this.enqueue(task.video, task.endpoint)
  }

  delete(id: string): void {
    const task = this.tasks.find(item => item.video.id === id)
    if (task && task.status !== 'completed' && task.status !== 'failed' && task.status !== 'queued') return
    this.storage.deleteDownload(id)
    this.covers.delete(id)
    this.tasks = this.tasks.filter(item => item.video.id !== id)
    this.publish(true)
  }

  cancel(id: string): void {
    if (this.tasks.some(task => task.video.id === id && task.status === 'downloading')) {
      this.handle?.cancel()
    }
  }

  private publish(save: boolean): void {
    if (save) {
      try {
        this.store.putSync('tasks', JSON.stringify(this.tasks))
        this.store.flushSync()
        this.storageError = ''
      } catch (_) {
        this.storageError = '无法保存下载记录'
      }
    }
    const state: DownloadQueueState = { tasks: this.tasks, storageError: this.storageError }
    this.listeners.forEach(listener => { listener(state) })
  }

  private update(task: DyDownloadTask, save: boolean = true): void {
    this.tasks = this.tasks.map(current => current.video.id === task.video.id ? task : current)
    this.publish(save)
  }

  private runNext(): void {
    const connection = this.connection
    if (!connection || this.active || dyTransferScheduler.playbackActive()) return
    const task = this.tasks.find(item => item.status === 'queued' && item.endpoint === connection.endpoint)
    if (!task) return
    this.active = true
    this.run(task, connection).finally(() => {
      this.active = false
      this.runNext()
    })
  }

  private async run(task: DyDownloadTask, connection: DownloadConnection): Promise<void> {
    const id = task.video.id
    const cover = this.covers.get(id)
    this.covers.delete(id)
    let stage: DyPendingVideo | undefined
    try {
      this.update(withStatus(task, 'starting'))
      const local = this.storage.find(id)
      if (local) {
        this.update(withStatus(task, 'completed'))
        return
      }
      const ticket = await new Promise<DyDownloadTicket>((resolve, reject) => {
        connection.dy.startDownload(task.endpoint, task.video.download_path ?? '/dy/download', id, resolve,
          error => { reject(new Error(error.message)) })
      })
      if (this.selectedEndpoint !== task.endpoint) throw new Error('当前电脑已切换')
      stage = this.storage.begin(id)
      const destination = stage.path
      this.update(withStatus(task, 'downloading'))
      const file = await new Promise<DownloadedFile>((resolve, reject) => {
        this.handle = connection.downloader.downloadToFile(ticket.download_id, destination, progress => {
          this.update(withStatus(task, 'downloading', progress.received_bytes, progress.total_bytes), false)
        }, resolve, error => { reject(new Error(errorMessage(error))) })
      })
      this.handle = undefined
      this.update(withStatus(task, 'saving', file.bytes_written))
      await this.storage.complete(stage, task.video, cover)
      this.update(withStatus(task, 'completed', file.bytes_written))
    } catch (error) {
      if (stage) this.storage.discard(stage)
      this.update(withStatus(task, 'failed', 0, undefined, (error as Error).message || '下载失败'))
    } finally {
      this.handle = undefined
    }
  }
}

let downloads: DyDownloads | undefined

export function dyDownloads(context: common.UIAbilityContext, storage: DyStorage): DyDownloads {
  downloads ??= new DyDownloads(context, storage)
  return downloads
}
