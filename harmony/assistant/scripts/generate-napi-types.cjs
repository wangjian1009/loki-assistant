const fs = require('node:fs');
const [metadata, models, output] = process.argv.slice(2);
const entries = fs.readFileSync(metadata, 'utf8').trim().split('\n').map(line => JSON.parse(line));
// 同一个 class 允许有多个 #[napi] impl 块（变体专属方法单独成块），方法要合并而不是互相覆盖。
// def 内部用字面 \n 分隔各方法，与下面 split('\\n') 的解析方式一致。
const implementations = new Map();
for (const { name, def } of entries.filter(item => item.kind === 'impl')) {
  implementations.set(name, implementations.has(name) ? `${implementations.get(name)}\\n${def}` : def);
}
const declarations = entries.flatMap(({ kind, name, def }) => {
  if (kind === 'impl') return [];
  if (kind === 'fn') return [def];
  if (kind === 'enum') {
    // enum 的成员定义用真实换行分隔，与 struct/interface 的字面 \n 不同
    const variants = def.split('\n').map(line => line.trim()).filter(Boolean);
    return [`export enum ${name} {\n${variants.map(line => `  ${line}`).join('\n')}\n}`];
  }
  if (kind !== 'struct' && kind !== 'interface') throw new Error(`未知 NAPI 声明类型 ${kind}`);
  const body = kind === 'struct' ? implementations.get(name) ?? '' : def;
  const lines = body.split('\\n').map(line => line.trim()).filter(Boolean);
  if (kind === 'struct' && !lines.some(line => line.startsWith('constructor('))) {
    lines.unshift('private constructor()');
  }
  return [`export ${kind === 'struct' ? 'class' : kind} ${name} {\n${lines.map(line => `  ${line}`).join('\n')}\n}`];
});
const contents = '// 原生方法由 Rust NAPI 宏生成。\n' + fs.readFileSync(models, 'utf8') +
  '\n' + declarations.join('\n\n') + '\n';
if (!fs.existsSync(output) || fs.readFileSync(output, 'utf8') !== contents) fs.writeFileSync(output, contents);
