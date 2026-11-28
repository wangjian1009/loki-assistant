export interface ComposerCommandRange {
  start: number
  end: number
  query: string
}

export interface ComposerCommandReplacement {
  start: number
  end: number
  text: string
}

export function composerCommandAt(text: string, selectionStart: number, selectionEnd: number): ComposerCommandRange | null {
  if (selectionStart !== selectionEnd || selectionEnd < 1 || selectionEnd > text.length) return null

  const prefix = /(?:^|\s)\/([\p{L}\p{N}\p{M}_:.+-]*)$/u.exec(text.slice(0, selectionEnd))
  if (!prefix) return null

  const tail = text.slice(selectionEnd)
  const suffix = /^[\p{L}\p{N}\p{M}_:.+-]*/u.exec(tail)?.[0] ?? ''
  if (tail.charAt(suffix.length) === '/') return null

  return {
    start: selectionEnd - prefix[1].length - 1,
    end: selectionEnd + suffix.length,
    query: prefix[1].toLowerCase()
  }
}

export function composerCommandReplacement(
  draft: string, range: ComposerCommandRange, name: string
): ComposerCommandReplacement {
  const next = draft.charAt(range.end)
  const separator = /\s/.test(next) ? next : ''
  return { start: range.start, end: range.end + separator.length, text: `/${name}${separator || ' '}` }
}
