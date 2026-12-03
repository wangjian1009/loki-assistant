import { UIAbility, Want } from '@kit.AbilityKit'
import { uniformTypeDescriptor } from '@kit.ArkData'
import { util } from '@kit.ArkTS'
import { window } from '@kit.ArkUI'
import { fileIo } from '@kit.CoreFileKit'
import { systemShare } from '@kit.ShareKit'
import { PAGE_BACKGROUND, setSystemColors } from 'app_ui'
import 'agent_viewer/src/main/ets/pages/AgentViewer'
import { ApplicationAgentViewerHost } from '../app/AgentViewerHost'
import { sharedApplication } from '../app/SharedApplication'

interface ShareParams {
  mode: 'share'
  shareUris: string[]
  shareImageUris: string[]
  shareText: string
  shareError: string
}

const MAX_SHARED_TEXT_BYTES = 2 * 1024 * 1024
const TEXT_UTD = 'general.text'
const LINK_UTD = 'general.hyperlink'
const IMAGE_UTD = 'general.image'
const FILE_UTD = 'general.file'

function belongsTo(utd: string, parent: string): boolean {
  if (!utd) return false
  if (utd === parent) return true
  try {
    return uniformTypeDescriptor.getTypeDescriptor(utd).belongsTo(parent)
  } catch (_) {
    return false
  }
}

function fileType(uri: string): string {
  const path = uri.split(/[?#]/, 1)[0]
  const name = path.substring(path.lastIndexOf('/') + 1)
  const dot = name.lastIndexOf('.')
  if (dot < 0) return FILE_UTD
  try {
    return uniformTypeDescriptor.getUniformDataTypeByFilenameExtension(name.substring(dot).toLowerCase())
  } catch (_) {
    return FILE_UTD
  }
}

async function readSharedText(uri: string): Promise<string> {
  const file = await fileIo.open(uri, fileIo.OpenMode.READ_ONLY)
  try {
    const stat = await fileIo.stat(file.fd)
    if (!stat.isFile()) throw new Error('分享的文本须为常规文件')
    if (stat.size > MAX_SHARED_TEXT_BYTES) throw new Error('分享的文本文件超过 2 MiB')
    const bytes = new Uint8Array(stat.size)
    let offset = 0
    while (offset < bytes.length) {
      const chunk = new ArrayBuffer(Math.min(64 * 1024, bytes.length - offset))
      const count = await fileIo.read(file.fd, chunk, { offset })
      if (count === 0) throw new Error('未能完整读取分享的文本文件')
      bytes.set(new Uint8Array(chunk, 0, count), offset)
      offset += count
    }
    return util.TextDecoder.create('utf-8', { fatal: true }).decodeToString(bytes)
  } finally {
    await fileIo.close(file)
  }
}

export default class AgentViewerAbility extends UIAbility {
  onCreate(want: Want): void { this.selectFromWant(want) }

  onNewWant(want: Want): void { this.selectFromWant(want) }

  private selectFromWant(want: Want): void {
    if (want.action === 'ohos.want.action.sendData') {
      void this.openShare(want)
      return
    }
    const sessionId = want.parameters?.sessionId
    if (typeof sessionId === 'string' && sessionId) {
      AppStorage.setOrCreate('lokiAgentSessionRequest', JSON.stringify([sessionId, Date.now()]))
    }
  }

  private async openShare(want: Want): Promise<void> {
    const params = await this.shareParams(want)
    const requests = AppStorage.get<string[]>('lokiAgentShareRequests') ?? []
    AppStorage.setOrCreate('lokiAgentShareRequests', [...requests, JSON.stringify(params)])
  }

  private async shareParams(want: Want): Promise<ShareParams> {
    const attachments = new Set<string>()
    const images = new Set<string>()
    const texts: string[] = []
    let shareError = ''
    for (const record of await this.shareRecords(want)) {
      const uri = record.uri
      if (!uri) {
        if (record.content) texts.push(record.content)
        continue
      }
      const localUri = /^(?:\/|(?:file|content|datashare):)/i.test(uri)
      if (/^(?:https?|ftp|mailto|tel):/i.test(uri) || (!localUri && belongsTo(record.utd, LINK_UTD))) {
        texts.push(uri)
        continue
      }
      const utd = record.utd && record.utd !== FILE_UTD ? record.utd : fileType(uri)
      if (belongsTo(utd, TEXT_UTD)) {
        try {
          const text = await readSharedText(uri)
          if (text) texts.push(text)
          else if (record.content) texts.push(record.content)
        } catch (error) {
          if (record.content) texts.push(record.content)
          else shareError = error instanceof Error && error.message ? error.message : '无法读取分享的文本文件'
        }
        continue
      }
      attachments.add(uri)
      if (belongsTo(utd, IMAGE_UTD)) images.add(uri)
      if (record.content) texts.push(record.content)
    }
    return {
      mode: 'share',
      shareUris: Array.from(attachments),
      shareImageUris: Array.from(images),
      shareText: texts.join('\n'),
      shareError
    }
  }

  private async shareRecords(want: Want): Promise<systemShare.SharedRecord[]> {
    try {
      const data = await systemShare.getSharedData(want)
      const records = data.getRecords()
      if (records.some(record => !!record.uri || !!record.content)) return records
    } catch (_) {
      // 兼容直接以 Want 传入文件 URI 的分享入口。
    }
    const uris = new Set<string>()
    if (want.uri) uris.add(want.uri)
    for (const parameter of [want.parameters?.uris, want.parameters?.['ability.params.stream']]) {
      if (!Array.isArray(parameter)) continue
      for (const item of parameter as Object[]) {
        if (typeof item === 'string') uris.add(item)
      }
    }
    const mime = (want.type ?? '').split(';', 1)[0].trim().toLowerCase()
    let utd = FILE_UTD
    if (mime === 'text/uri-list') utd = LINK_UTD
    else if (mime.startsWith('text/')) utd = TEXT_UTD
    else if (mime.startsWith('image/')) utd = IMAGE_UTD
    return Array.from(uris, (uri): systemShare.SharedRecord => ({ utd, uri }))
  }

  onWindowStageCreate(windowStage: window.WindowStage): void {
    AppStorage.setOrCreate('lokiAgentAttachmentCache', this.context.cacheDir)
    AppStorage.setOrCreate('lokiAgentViewerHost', new ApplicationAgentViewerHost(sharedApplication(this.context.filesDir)))
    windowStage.loadContentByName('AgentViewer').then(() => {
      windowStage.getMainWindowSync().setWindowBackgroundColor(PAGE_BACKGROUND)
      setSystemColors(this.context)
    }).catch((error: Error) => {
      console.error('打开AI 远程对话页面失败：' + error.message)
    })
  }

  onForeground(): void {
    AppStorage.setOrCreate('lokiAgentViewerForeground', true)
  }

  onBackground(): void {
    AppStorage.setOrCreate('lokiAgentViewerForeground', false)
  }
}
