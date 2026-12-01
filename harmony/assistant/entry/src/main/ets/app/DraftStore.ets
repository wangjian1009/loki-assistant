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
  endpointId?: string
  sessionId: string
  sessionTitle: string
  createdAt: number
  updatedAt: number
}

interface StoredFile { drafts: DraftRecord[] }

function draftFile(directory: string): string {
  return directory + '/drafts.json'
}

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
  private directory: string

  constructor(directory: string) {
    this.directory = directory
  }

  async load(): Promise<DraftRecord[]> {
    return this.readAll()
  }

  private readAll(): DraftRecord[] {
    const path: string = draftFile(this.directory)
    if (!fileIo.accessSync(path)) return []
    const stored: StoredFile = JSON.parse(fileIo.readTextSync(path)) as StoredFile
    if (!stored || !Array.isArray(stored.drafts)) throw new Error('草稿文件格式无效')
    return stored.drafts.filter((d: DraftRecord): boolean =>
      typeof d.id === 'string' && d.id.length > 0 &&
      typeof d.text === 'string' &&
      Array.isArray(d.attachments) &&
      typeof d.sessionId === 'string' &&
      typeof d.sessionTitle === 'string' &&
      typeof d.createdAt === 'number' &&
      typeof d.updatedAt === 'number'
    ).sort((a: DraftRecord, b: DraftRecord): number => b.updatedAt - a.updatedAt)
  }

  async save(record: DraftRecord): Promise<DraftRecord> {
    const drafts: DraftRecord[] = this.readAll()
    const index: number = drafts.findIndex((d: DraftRecord): boolean => d.id === record.id)
    if (index >= 0) {
      drafts[index] = record
    } else {
      drafts.unshift(record)
    }
    this.writeAll(drafts)
    return record
  }

  async remove(id: string): Promise<void> {
    const drafts = this.readAll()
    const remaining = drafts.filter((d: DraftRecord): boolean => d.id !== id)
    if (remaining.length !== drafts.length) this.writeAll(remaining)
  }

  private writeAll(drafts: DraftRecord[]): void {
    const stored: StoredFile = { drafts: drafts }
    const content: string = JSON.stringify(stored)
    const path: string = draftFile(this.directory)
    const tmp: string = path + '.tmp'
    writeText(tmp, content)
    fileIo.renameSync(tmp, path)
  }

  create(text: string, attachments: DraftAttachment[], sessionId: string, sessionTitle: string): DraftRecord {
    const now: number = Date.now()
    return { id: generateId(), text: text, attachments: attachments, sessionId: sessionId,
      sessionTitle: sessionTitle, createdAt: now, updatedAt: now }
  }
}
