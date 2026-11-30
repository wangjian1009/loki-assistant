import { MailContent } from 'liblokiworkspace.so'

export interface MailReaderData {
  subject: string
  content?: MailContent
  loading: boolean
  error: string
  hasSource: boolean
}

export function mailReaderData(subject: string, loading: boolean = false, content?: MailContent,
  error: string = '', hasSource: boolean = false): MailReaderData {
  return { subject, content, loading, error, hasSource }
}
