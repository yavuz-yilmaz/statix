// The same Node distribution and parser as the CodeSearchNet pilot. Never run snippets.
const acorn = require('internal/deps/acorn/acorn/dist/acorn');
const vm = require('node:vm');
const fs = require('node:fs');
const canonical = tree => JSON.stringify(tree, (k,v) =>
  ['loc','start','end'].includes(k) ? undefined : typeof v === 'bigint' ? String(v) : v);

function parse(code) {
  new vm.Script(code);
  const {body} = acorn.parse(code, {ecmaVersion: 'latest', locations: true});
  if (body.length !== 1 || body[0].type !== 'FunctionDeclaration') return null;
  return body[0];
}

function* walk(node) {
  if (!node || !node.type) return;
  yield node;
  for (const child of Object.values(node)) {
    if (Array.isArray(child)) {
      for (const element of child) yield* walk(element);
    } else if (child?.type) yield* walk(child);
  }
}

function handlerOf(fn) {
  const tries = [...walk(fn)].filter(n => n.type === 'TryStatement');
  if (tries.length !== 1 || tries[0].finalizer) return null;
  const h = tries[0].handler;
  if (h?.param?.type !== 'Identifier' || !h.body.body.length) return null;
  const [first] = h.body.body;
  const positive = h.body.body.length === 1 && first.type === 'ThrowStatement' &&
    first.argument.type === 'Identifier' && first.argument.name === h.param.name;
  if (!positive && [...walk(h.body)].some(n => n.type === 'ThrowStatement')) return null;
  return {node:h, positive};
}

function target(fn, kind, positive) {
  if (kind === 'js_catch') {
    const h = handlerOf(fn);
    if (h?.positive === positive) return h.node;
  } else {
    const body = fn.body.body;
    const call = body.at(positive ? -1 : -2);
    const ret = body.at(positive ? -2 : -1);
    if (call?.type === 'ExpressionStatement' && call.expression.type === 'CallExpression' &&
        ret?.type === 'ReturnStatement' && body.slice(0,-2).every(n =>
          ['VariableDeclaration','ExpressionStatement'].includes(n.type))) return call;
  }
  return null;
}

function variant(code, kind, positive, format) {
  const fn = parse(code);
  if (!fn) return null;
  const node = target(fn, kind, positive);
  if (!node) return null;
  if (format) {
    const lines = code.split('\n');
    const i = node.loc.start.line - 1;
    if (format === 'indent') lines[i] = '  ' + lines[i];
    else lines.splice(i, 0, format === 'comment' ? '// processing' : '');
    const changed = lines.join('\n');
    if (canonical(parse(changed)) !== canonical(fn)) return null;
    return variant(changed, kind, positive, null);
  }
  const first = node.loc.start.line;
  return {code, span:[first, kind === 'js_catch' ? first : node.loc.end.line]};
}

function candidates(code, natural, format) {
  const fn = parse(code);
  if (!fn) return {};
  const result = {};
  const h = handlerOf(fn);
  if (natural) {
    if (h) result.js_catch = {positive:h.positive, original:variant(code,'js_catch',h.positive)};
    return result;
  }
  for (const kind of ['js_dead','js_catch']) {
    const node = target(fn, kind, false);
    if (!node) continue;
    let changed;
    if (kind === 'js_catch') {
      const name = code.slice(node.param.start,node.param.end);
      changed = code.slice(0,node.body.start) + '{ throw ' + name + '; }' + code.slice(node.body.end);
    } else {
      const ret = fn.body.body.at(-1);
      if (node.loc.end.line >= ret.loc.start.line) continue;
      changed = code.slice(0,node.start) + code.slice(ret.start,ret.end) +
        code.slice(node.end,ret.start) + code.slice(node.start,node.end) + code.slice(ret.end);
      // Reject automatic semicolon insertion or other changes beyond the swap.
      const check = parse(changed);
      if (!check) continue;
      const tail = check.body.body;
      tail.splice(-2,2,tail.at(-1),tail.at(-2));
      if (canonical(check) !== canonical(fn)) continue;
    }
    const cases = [variant(code,kind,false),variant(changed,kind,true),
                   variant(code,kind,false,format),variant(changed,kind,true,format)];
    if (cases.every(Boolean)) result[kind] = {cases,format};
  }
  return result;
}

const rows = JSON.parse(fs.readFileSync(0, 'utf8'));
const results = rows.map(({code, natural, format}) => {
  try {return candidates(code,natural,format);}
  catch(e) {
    if (e instanceof SyntaxError || e instanceof RangeError) return {};
    throw e;
  }
});
console.log(JSON.stringify({results, node:process.version, acorn:acorn.version}));
