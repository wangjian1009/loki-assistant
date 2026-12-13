import { Want } from '@kit.AbilityKit'
import { fileIo, fileUri } from '@kit.CoreFileKit'
import { systemShare } from '@kit.ShareKit'
import { ArchiveHost } from './ArchiveHost'
import { scheduleArchive } from './ArchiveWork'

const SEND_DATA = 'ohos.want.action.sendData'

function fileName(uri: string, fallback: string): string {
  try {
    return new fileUri.FileUri(uri).name || fallback
  } catch (_) {
    return fallback
  }
}

async function shareRecords(want: Want): Promise<systemShare.SharedRecord[]> {
  try {
    const records = (await systemShare.getSharedData(want)).getRecords()
    if (records.some(record => !!record.uri || !!record.content)) return records
  } catch (_) {
    // 兼容直接以 Want 传入的分享内容。
  }
  const uris = new Set<string>()
  if (want.uri) uris.add(want.uri)
  for (const parameter of [want.parameters?.uris, want.parameters?.['ability.params.stream']]) {
    if (typeof parameter === 'string') uris.add(parameter)
    if (!Array.isArray(parameter)) continue
    for (const item of parameter as Object[]) {
      if (typeof item === 'string') uris.add(item)
    }
  }
  const records = Array.from(uris, (uri): systemShare.SharedRecord => ({ utd: 'general.file', uri }))
  const text = want.parameters?.['ability.params.text']
  if (typeof text === 'string' && text.length) records.push({ utd: 'general.text', content: text })
  return records
}

export class ArchiveShareReceiver {
  private captures: Promise<void> = Promise.resolve()
  private readonly host: ArchiveHost
  private readonly bundleName: string
  private readonly showFeedback: (message: string) => void

  constructor(host: ArchiveHost, bundleName: string, showFeedback: (message: string) => void) {
    this.host = host
    this.bundleName = bundleName
    this.showFeedback = showFeedback
  }

  accept(want: Want): void {
    if (want.action !== SEND_DATA) return
    const receivedAt = Math.floor(Date.now() / 1000)
    this.showFeedback('正在保存分享内容…')
    this.captures = this.captures.then(() => this.capture(want, receivedAt)).catch(() => {
      this.showFeedback('无法保存分享内容，请重试。')
    })
  }

  private async capture(want: Want, receivedAt: number): Promise<void> {
    const records = await shareRecords(want)
    await this.host.prepare().catch(() => {})
    const archive = await this.host.openArchive()
    const seen = new Set<string>()
    let saved = 0
    let failed = 0
    for (let index = 0; index < records.length; index++) {
      const record = records[index]
      const sequence = records.length > 1 ? ' ' + (index + 1) : ''
      const uri = record.uri ?? ''
      if (uri && !seen.has(uri)) {
        seen.add(uri)
        try {
          if (/^(?:https?|ftp|mailto|tel):/i.test(uri)) {
            await archive.enqueueText('链接' + sequence + '.txt', uri, receivedAt)
          } else {
            const authority = /^file:\/\/([\w.]+)\//i.exec(uri)?.[1]
            if (!authority || authority.toLowerCase() === this.bundleName.toLowerCase()) {
              throw new Error('分享未提供可读取的文件 URI')
            }
            const file = await fileIo.open(uri, fileIo.OpenMode.READ_ONLY)
            try {
              await archive.enqueueFile(fileName(uri, record.title || '分享文件' + sequence), file.fd, receivedAt)
            } finally {
              await fileIo.close(file)
            }
          }
          saved++
          if (saved === 1) scheduleArchive(this.bundleName)
        } catch (_) {
          failed++
        }
      }
      if (record.content && record.content !== uri) {
        try {
          await archive.enqueueText('分享文字' + sequence + '.txt', record.content, receivedAt)
          saved++
          if (saved === 1) scheduleArchive(this.bundleName)
        } catch (_) {
          failed++
        }
      }
    }
    let feedback = saved > 0 ? '已接收 ' + saved + ' 项' : '没有可归档的分享内容'
    if (failed > 0) feedback = (saved > 0 ? feedback + '，' : '') + '有 ' + failed + ' 项未能保存，请重试。'
    this.showFeedback(feedback)
  }
}
