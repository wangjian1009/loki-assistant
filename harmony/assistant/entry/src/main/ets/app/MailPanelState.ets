import { Mail, MailContent, MailSyncPhase, ResponsError, StatusSnapshot, previewMail, readMailAttachment } from 'liblokiworkspace.so'
import { MailReaderData, mailReaderData } from './MailReaderData'
import { MailRowAction } from '../panels/mail/MailRow'
import { Workspace } from '../workspace/Workspace'

export interface MailPanelRow {
  id: string
  subject: string
}

interface MailPanelData {
  unreadCount: number | null
  rows: MailPanelRow[]
  expanded: boolean
  canSync: boolean
  syncing: boolean
  online: boolean
  feedback: string
  progressDetail: string
  failed: boolean
}

function syncProgressText(phase: MailSyncPhase | undefined): string {
  switch (phase) {
    case 'queued': return '等待同步'
    case 'downloading': return '正在下载邮件…'
    case 'indexing': return '正在更新索引…'
    case 'refreshing': return '正在刷新未读邮件…'
    default: return '正在提交同步请求…'
  }
}

@Observed
export class MailPanelState {
  data: MailPanelData = {
    unreadCount: null, rows: [], expanded: false, canSync: false, syncing: false, online: false,
    feedback: '', progressDetail: '', failed: false
  }
  reader: MailReaderData = mailReaderData('')
  readerOpen: boolean = false
  actionPending: boolean = false
  private source?: Uint8Array
  private readerId: string = ''
  private readerVersion: number = 0
  private workspace?: Workspace
  private dashboard: StatusSnapshot | null = null
  private online: boolean = false
  private expanded: boolean = false
  private submission?: string
  private startError: string = ''

  update(workspace: Workspace | undefined, dashboard: StatusSnapshot | null, online: boolean): void {
    if (dashboard?.generation !== this.dashboard?.generation || dashboard?.endpoint_id !== this.dashboard?.endpoint_id) {
      this.expanded = false
      this.submission = undefined
      this.startError = ''
      this.actionPending = false
      this.closeReader()
    }
    this.workspace = workspace
    this.dashboard = dashboard
    this.online = online
    if (this.submission !== undefined && this.submission !== this.activityKey()) {
      this.submission = undefined
    }
    this.publish()
  }

  openReader(row: MailPanelRow): void {
    this.readerId = row.id
    this.reader = mailReaderData(row.subject, true)
    this.readerOpen = true
    this.loadReader()
  }

  closeReader(): void {
    this.readerId = ''
    this.readerVersion += 1
    this.source = undefined
    this.reader = mailReaderData('')
    this.readerOpen = false
  }

  async loadReader(): Promise<void> {
    const id = this.readerId
    const version = ++this.readerVersion
    if (!id) return
    this.source = undefined
    this.reader = mailReaderData(this.reader.subject, true)
    try {
      const endpoint = this.dashboard?.endpoint_id ?? ''
      const mail = await this.connectedMail()
      if (version !== this.readerVersion) return
      const source = await new Promise<Uint8Array>((resolve, reject) => {
        mail.message(endpoint, id, (value: Uint8Array) => { resolve(value) },
          (error: ResponsError) => { reject(error) })
      })
      if (version !== this.readerVersion) return
      this.source = source
      let message: MailContent | null = null
      try { message = await previewMail(source) } catch (_) {}
      if (version !== this.readerVersion) return
      const subject = message?.subject ?? this.reader.subject
      this.reader = mailReaderData(subject, false, message ?? undefined,
        message ? '' : '无法预览这封邮件', true)
    } catch (error) {
      if (version !== this.readerVersion) return
      this.reader = mailReaderData(this.reader.subject, false, undefined,
        (error as Error).message || '无法读取邮件，请重试')
    }
  }

  async readFile(index: number): Promise<Uint8Array> {
    const source = this.source
    if (!source) throw new Error('邮件尚未加载')
    return index < 0 ? source : readMailAttachment(source, index)
  }

  async applyAction(id: string, action: MailRowAction): Promise<void> {
    if (this.actionPending) return
    const endpoint = this.dashboard?.endpoint_id ?? ''
    const generation = this.dashboard?.generation
    this.actionPending = true
    try {
      const mail = await this.connectedMail()
      await new Promise<void>((resolve, reject) => {
        const success = () => { resolve() }
        const failure = (error: ResponsError) => { reject(error) }
        switch (action) {
          case 'read': mail.markRead(endpoint, id, success, failure); break
          case 'archive': mail.archive(endpoint, id, success, failure); break
          case 'trash': mail.trash(endpoint, id, success, failure); break
        }
      })
    } finally {
      if (endpoint === this.dashboard?.endpoint_id && generation === this.dashboard?.generation) {
        this.actionPending = false
      }
    }
  }

  private async connectedMail(): Promise<Mail> {
    const workspace = this.workspace
    const endpoint = this.dashboard?.endpoint_id
    const generation = this.dashboard?.generation
    if (!workspace || !endpoint || !this.online) throw new Error('电脑未连接')
    const native = await workspace.open()
    if (!this.online || endpoint !== this.dashboard?.endpoint_id || generation !== this.dashboard?.generation) {
      throw new Error('电脑连接已切换')
    }
    return native.openMail()
  }

  toggleExpanded(): void {
    this.expanded = !this.expanded
    this.publish()
  }

  async startSync(): Promise<void> {
    const workspace = this.workspace
    const endpoint = this.dashboard?.endpoint_id
    const generation = this.dashboard?.generation
    if (!this.data.canSync || !workspace || !endpoint) return
    this.submission = this.activityKey()
    this.startError = ''
    this.publish()
    try {
      const native = await workspace.open()
      if (generation !== this.dashboard?.generation) return
      if (!this.online) throw new Error('连接中断，请重新同步')
      native.openMail().startSync(endpoint)
    } catch (error) {
      if (generation !== this.dashboard?.generation) return
      this.submission = undefined
      this.startError = (error as Error).message || '无法启动邮件同步'
      this.publish()
    }
  }

  private activityKey(): string {
    return JSON.stringify(this.dashboard?.mail_activity ?? null)
  }

  private publish(): void {
    const mail = this.dashboard?.mail
    const subjects = mail?.unread_subjects ?? []
    const messageIds = mail?.unread_message_ids ?? []
    const activity = this.dashboard?.mail_activity
    const phase = activity?.sync?.phase
    const failure = this.startError || activity?.error?.message || activity?.sync?.error || ''
    const failed = !!failure || phase === 'failed'
    const submitting = this.submission !== undefined
    const syncing = submitting ||
      (!failed && phase !== 'completed' && (!!activity?.receiving || !!phase))
    const messages = activity?.sync?.messages ?? []
    let feedback = ''
    if (syncing) {
      feedback = syncProgressText(submitting ? undefined : phase)
    } else if (failed) {
      feedback = failure || '同步失败'
    } else if (phase === 'completed') {
      feedback = '同步完成'
    }
    const next: MailPanelData = {
      unreadCount: mail?.unread_count ?? null,
      rows: subjects.map((subject: string, index: number): MailPanelRow => ({
        id: messageIds.length === subjects.length ? messageIds[index] : '', subject: subject
      })),
      expanded: this.expanded,
      canSync: this.online && !!this.workspace && !!this.dashboard?.endpoint_id && !syncing,
      syncing,
      online: this.online,
      feedback,
      progressDetail: syncing && !submitting && messages.length > 0 ? messages[messages.length - 1].trim() : '',
      failed: !syncing && failed
    }
    if (JSON.stringify(next) !== JSON.stringify(this.data)) this.data = next
  }
}
