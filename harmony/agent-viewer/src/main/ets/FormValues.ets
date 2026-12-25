import { ViewerForm, ViewerFormField } from './ConversationLayout'

export type ViewerFormAction = 'accept' | 'decline' | 'cancel'
export type ViewerFormValues = Record<string, string | number | boolean | string[]>

export interface FormResponse {
  values: ViewerFormValues
  error: string
}

// 编辑中的数字保留原文，提交时才转换，避免输入负号或小数点时被截断。
export function initialFormValues(form: ViewerForm): Map<string, string[]> {
  const values = new Map<string, string[]>()
  for (const field of form.fields) {
    if (field.value !== null) {
      values.set(field.key, Array.isArray(field.value) ? field.value : [String(field.value)])
    }
  }
  return values
}

export function toggleFormOption(field: ViewerFormField, current: string[], value: string): string[] {
  if (current.includes(value)) return current.filter(item => item !== value)
  return field.type === 'multi-select' ? current.concat([value]) : [value]
}

export function formResponse(form: ViewerForm, inputs: Map<string, string[]>): FormResponse {
  const values: ViewerFormValues = {}
  for (const field of form.fields) {
    const selected = inputs.get(field.key) ?? []
    const text = selected[0] ?? ''
    if (field.type === 'boolean') {
      values[field.key] = text === 'true'
    } else if (field.type === 'multi-select') {
      if (selected.length > 0) values[field.key] = selected
    } else if (field.type === 'number' || field.type === 'integer') {
      if (!text.trim()) continue
      const number = Number(text)
      if (!Number.isFinite(number) || (field.type === 'integer' && !Number.isSafeInteger(number))) {
        return { values: {}, error: '请为「' + field.title + '」输入有效的' + (field.type === 'integer' ? '整数' : '数字') }
      }
      values[field.key] = number
    } else if (field.type === 'string' || field.type === 'single-select') {
      if (text !== '') values[field.key] = text
    } else if (field.required) {
      return { values: {}, error: '「' + field.title + '」的字段类型暂不支持，请在电脑上处理' }
    }
  }
  return { values, error: '' }
}
