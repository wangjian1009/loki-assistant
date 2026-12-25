export interface ViewerBlock {
  id: string
  kind: string
  title: string
  text: string
  parentId: string
  collapsed: boolean | null
  permission: ViewerPermission | null
  form: ViewerForm | null
}

export interface ViewerPermissionOption {
  optionId: string
  kind: string
  label: string
}

export interface ViewerPermission {
  id: string
  title: string
  toolKind: string
  options: ViewerPermissionOption[]
}

export interface ViewerFormOption {
  value: string
  title: string
  description: string
}

export interface ViewerFormField {
  key: string
  type: string
  title: string
  description: string
  required: boolean
  options: ViewerFormOption[]
  value: string | number | boolean | string[] | null
}

export interface ViewerForm {
  id: string
  message: string
  fields: ViewerFormField[]
}

export interface ConversationRow {
  id: string
  kind: string
  title: string
  text: string
  depth: number
  foldable: boolean
  collapsed: boolean
  permission: ViewerPermission | null
  form: ViewerForm | null
}

export function conversationRows(blocks: ViewerBlock[], folds: Map<string, boolean>): ConversationRow[] {
  const byId = new Map<string, ViewerBlock>()
  const continuation = new Map<string, string>()
  for (const block of blocks) {
    if (block.kind === 'continuation') {
      continuation.set(block.parentId, (continuation.get(block.parentId) ?? '') + block.text)
    } else {
      byId.set(block.id, block)
    }
  }
  const rows: ConversationRow[] = []
  for (const block of blocks) {
    if (block.kind === 'continuation' && byId.has(block.parentId)) continue
    const parent = byId.get(block.parentId)
    // 待确认的权限请求和表单必须始终可见，即使所在活动分组处于折叠状态。
    if (!block.permission && !block.form && parent?.kind === 'group' && (folds.get(parent.id) ?? parent.collapsed ?? true)) continue
    const kind = block.kind === 'continuation' ? 'system' : block.kind
    const body = block.text + (continuation.get(block.id) ?? '')
    const foldable = kind === 'group' || (body.length > 0 &&
      (block.collapsed != null || kind === 'tool' || kind === 'thought'))
    const collapsed = folds.get(block.id) ??
      (kind === 'tool' || kind === 'thought' ? true : block.collapsed ?? true)
    rows.push({
      id: block.id, kind, title: block.title, text: body, depth: parent?.kind === 'group' ? 1 : 0,
      foldable, collapsed: foldable && collapsed, permission: block.permission, form: block.form
    })
  }
  return rows
}
