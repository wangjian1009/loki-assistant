import { url } from '@kit.ArkTS'
import { RssArticle } from 'liblokiworkspace.so'
import { RSS_BACKGROUND, RSS_DIVIDER } from './RssTheme'

export const ARTICLE_ORIGIN = 'https://rss.invalid/'

export function webAddress(value?: string): url.URL | undefined {
  const address = value?.trim() ?? ''
  if (!/^https?:\/\//i.test(address)) {
    return undefined
  }
  try {
    const parsed = url.URL.parseURL(address)
    return parsed.hostname && parsed.hostname !== 'rss.invalid' && !parsed.username && !parsed.password
      ? parsed : undefined
  } catch (_) {
    return undefined
  }
}

export function readingBackground(dark: boolean): string {
  return dark ? '#222321' : RSS_BACKGROUND
}

export function readingText(dark: boolean): string {
  return dark ? '#E2E1DD' : '#484845'
}

function articleStyle(size: number, spaced: boolean, dark: boolean): string {
  return '<style>' +
    `body{margin:0;padding:0 20px 36px;font:${size}px/${spaced ? 1.85 : 1.6} -apple-system,"PingFang SC",sans-serif;` +
    `color:${readingText(dark)};background:${readingBackground(dark)};overflow-wrap:anywhere}` +
    `.rss-original{display:block;margin-bottom:.38em;font-size:.94em;color:${dark ? '#A6A6A1' : '#74756F'}}` +
    'body>:first-child{margin-top:0}p{margin:0 0 1em}a{color:inherit;text-underline-offset:3px}' +
    'h1,h2,h3,h4{line-height:1.35;margin:1.2em 0 .6em}h1{font-size:1.5em}h2{font-size:1.25em}' +
    'figure{margin:1em 0}img,video,iframe{max-width:100%}img{height:auto}' +
    'body>img:first-child,body>:is(p,figure,a):first-child>img:only-child,' +
    'body>:is(p,figure):first-child>a:only-child>img:only-child{' +
    'display:block;max-width:100vw;margin-inline:-20px;margin-bottom:1em}' +
    `blockquote{margin:12px 0;padding-left:14px;border-left:3px solid ${dark ? '#62625F' : RSS_DIVIDER}}` +
    'pre{white-space:pre-wrap;font-size:.94em}body>pre:only-child{font:inherit}' +
    'table{display:block;overflow-x:auto}ul,ol{padding-left:1.5em}</style>'
}

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
}

export function articleHtml(entry: RssArticle, size: number = 16, spaced: boolean = false, dark: boolean = false): string {
  // 只借用原文地址解析相对链接，保留 loadData 文档自身的来源。
  const link = webAddress(entry.link)
  const base = link ? `<base href="${escapeHtml(link.href).replace(/"/g, '&quot;')}">` : ''
  const body = entry.content ?? ''
  const inner = entry.translation?.html ?? (entry.content_type === 'text/plain'
    ? `<pre>${escapeHtml(body)}</pre>`
    : body)
  return `<!doctype html><html><head><meta charset="utf-8">` +
    `<meta name="viewport" content="width=device-width,initial-scale=1">` +
    `${base}${articleStyle(size, spaced, dark)}</head><body>${inner}</body></html>`
}

// 只读当前网页已展示的文字，不把网页 HTML 或脚本带入阅读视图。
export const EXTRACT_ARTICLE_TEXT = `(() => {
  const article = document.querySelector('[itemprop="articleBody"], article, .entry-content, .post-content')
    || document.querySelector('main, [role="main"]');
  if (!article) return '';
  const blocks = Array.from(article.querySelectorAll('h1,h2,h3,h4,p,li,pre,blockquote'));
  return blocks.filter(node => node.getClientRects().length &&
    !node.closest('nav,aside,footer,form,[aria-hidden=true]') &&
    !node.parentElement.closest('li,blockquote'))
    .map(node => node.innerText.trim()).filter(Boolean).join('\\n\\n');
})()`
