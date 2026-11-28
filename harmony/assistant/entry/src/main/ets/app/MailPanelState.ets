import { MailSyncPhase, StatusSnapshot } from 'liblokiworkspace.so'
import { Workspace } from '../workspace/Workspace'

interface MailPanelData {
  unreadCount: number | null
  subjects: string[]
  expanded: boolean
  canSync: boolean
  syncing: boolean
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
    unreadCount: null, subjects: [], expanded: false, canSync: false, syncing: false,
    feedback: '', progressDetail: '', failed: false
  }
  private workspace?: Workspace
  private dashboard: StatusSnapshot | null = null
  private online: boolean = false
  private expanded: boolean = false
  private submission?: string
  private startError: string = ''

  update(workspace: Workspace | undefined, dashboard: StatusSnapshot | null, online: boolean): void {
    if (dashboard?.generation !== this.dashboard?.generation) {
      this.expanded = false
      this.submission = undefined
      this.startError = ''
    }
    this.workspace = workspace
    this.dashboard = dashboard
    this.online = online
    if (this.submission !== undefined && this.submission !== this.activityKey()) {
      this.submission = undefined
    }
    this.publish()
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
      subjects: mail?.unread_subjects ?? [],
      expanded: this.expanded,
      canSync: this.online && !!this.workspace && !!this.dashboard?.endpoint_id && !syncing,
      syncing,
      feedback,
      progressDetail: syncing && !submitting && messages.length > 0 ? messages[messages.length - 1].trim() : '',
      failed: !syncing && failed
    }
    if (JSON.stringify(next) !== JSON.stringify(this.data)) this.data = next
  }
}
