import { fileIo } from '@kit.CoreFileKit'
import { util } from '@kit.ArkTS'

export interface DraftAttachment {
  name: string
  uri: string
  type: string
}

export interface DraftRecord {
  id: string
  text: string
  attachments: DraftAttachment[]
  createdAt: number
  updatedAt: number
}

interface StoredFile { drafts: DraftRecord[] }

function generateId(): string {
  const chars: string = 'abcdefghijklmnopqrstuvwxyz0123456789'
  let id: string = ''
  for (let i: number = 0; i < 16; i++) {
    id += chars.charAt(Math.floor(Math.random() * chars.length))
  }
  return 'd' + id
}

function writeText(path: string, text: string): void {
  const encoder: util.TextEncoder = new util.TextEncoder()
  const data: Uint8Array = encoder.encodeInto(text)
  const file: fileIo.File = fileIo.openSync(path, fileIo.OpenMode.CREATE | fileIo.OpenMode.WRITE_ONLY | fileIo.OpenMode.TRUNC)
  try {
    if (fileIo.writeSync(file.fd, data.buffer, { length: data.byteLength }) !== data.byteLength) {
      throw new Error('草稿写入不完整')
    }
  } finally {
    fileIo.closeSync(file)
  }
}

export class DraftStore {
  private readonly directory: string
  private readonly root: string

  constructor(directory: string) {
    this.directory = directory
    this.root = directory + '/drafts'
  }

  load(): DraftRecord[] {
    const index = this.root + '/index.json'
    const path = fileIo.accessSync(index) ? index : this.directory + '/drafts.json'
    if (!fileIo.accessSync(path)) return []
    const stored: StoredFile = JSON.parse(fileIo.readTextSync(path)) as StoredFile
    if (!stored || !Array.isArray(stored.drafts)) throw new Error('草稿文件格式无效')
    return stored.drafts.filter((d: DraftRecord): boolean =>
      d !== null && typeof d.id === 'string' && d.id.length > 0 &&
      typeof d.text === 'string' &&
      Array.isArray(d.attachments) &&
      typeof d.createdAt === 'number' &&
      typeof d.updatedAt === 'number'
    ).sort((a: DraftRecord, b: DraftRecord): number => b.updatedAt - a.updatedAt)
  }

  save(record: DraftRecord): void {
    const drafts: DraftRecord[] = this.load()
    const index: number = drafts.findIndex((d: DraftRecord): boolean => d.id === record.id)
    if (index >= 0) {
      drafts[index] = record
    } else {
      drafts.unshift(record)
    }
    this.writeAll(drafts)
  }

  async remove(id: string): Promise<DraftRecord[]> {
    const drafts = this.load()
    const remaining = drafts.filter((d: DraftRecord): boolean => d.id !== id)
    if (remaining.length !== drafts.length) this.writeAll(remaining)
    this.removeAttachmentDirectories(id)
    return remaining
  }

  private writeAll(drafts: DraftRecord[]): void {
    const stored: StoredFile = { drafts: drafts }
    const content: string = JSON.stringify(stored)
    if (!fileIo.accessSync(this.root)) fileIo.mkdirSync(this.root, true)
    const path = this.root + '/index.json'
    const tmp: string = path + '.tmp'
    writeText(tmp, content)
    fileIo.renameSync(tmp, path)
  }

  create(text: string, attachments: DraftAttachment[]): DraftRecord {
    const now: number = Date.now()
    return { id: generateId(), text: text, attachments: attachments, createdAt: now, updatedAt: now }
  }

  prepareAttachmentDirectory(id: string): string {
    if (!/^d[a-z0-9]{16}$/.test(id)) throw new Error('草稿目录无效')
    const path = this.root + '/attachments/' + id
    if (!fileIo.accessSync(path)) fileIo.mkdirSync(path, true)
    return path
  }

  private removeAttachmentDirectories(id: string): void {
    if (!/^d[a-z0-9]{16}$/.test(id)) return
    for (const path of [this.root + '/attachments/' + id, this.directory + '/draft-attachments/' + id]) {
      try {
        if (fileIo.accessSync(path)) fileIo.rmdirSync(path)
      } catch (_) {
        // 附件清理失败时保留文件，草稿索引已更新。
      }
    }
  }
}
