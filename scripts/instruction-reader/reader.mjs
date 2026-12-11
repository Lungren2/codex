import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { homedir } from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";

// Use the compiler already declared by this checkout's TypeScript SDK.
const ts = createRequire(new URL("../../sdk/typescript/package.json", import.meta.url))("typescript");
const defaultCatalog = new URL("./instructions.json", import.meta.url);
const kinds = new Set(["jsx", "call", "assertion", "throw", "catch"]);

function checkSelector(selector) {
  if (!kinds.has(selector?.kind) ||
      Object.keys(selector).some(k => !["kind", "name", "arg0Contains"].includes(k)) ||
      (selector.name !== undefined && !(Array.isArray(selector.name) && selector.name.every(n => typeof n === "string"))) ||
      (selector.arg0Contains !== undefined && typeof selector.arg0Contains !== "string")) {
    throw new Error("Invalid code selector: " + JSON.stringify(selector));
  }
}

export function loadCatalog({
  catalog = defaultCatalog,
  skills = path.join(process.env.CODEX_HOME || path.join(homedir(), ".codex"), "skills"),
} = {}) {
  const { version, instructions } = JSON.parse(readFileSync(catalog, "utf8"));
  if (version !== 1 || !Array.isArray(instructions)) throw new Error("Expected a version 1 instruction catalog");
  const byId = new Map();
  const docs = new Map();
  for (const rule of instructions) {
    if (!rule.id || byId.has(rule.id)) throw new Error("Missing or duplicate instruction ID: " + rule.id);
    checkSelector(rule.at);
    if (rule.within) checkSelector(rule.within);
    for (const selector of rule.contains ?? []) checkSelector(selector);
    const [relative, prefix] = rule.source;
    const file = path.resolve(skills, relative);
    const rooted = path.relative(skills, file);
    if (!rooted || rooted.startsWith("..") || path.isAbsolute(rooted) || !prefix) throw new Error("Invalid instruction source");
    if (!docs.has(file)) docs.set(file, readFileSync(file, "utf8").split(/\r?\n/));
    const lines = docs.get(file);
    const matches = lines.flatMap((line, i) => line.replace(/^\s*[-*]\s+/, "").startsWith(prefix) ? [i] : []);
    if (matches.length !== 1) throw new Error(rule.id + ": expected exactly one source anchor in " + file);
    const begin = matches[0];
    let end = begin + 1;
    while (end < lines.length && lines[end].trim() && !/^\s*(?:[-*] |\d+\. |#|```)/.test(lines[end])) end++;
    const text = lines.slice(begin, end).join(" ").replace(/^\s*[-*]\s+/, "").trim();
    if (text.length > 1000) throw new Error(rule.id + ": instruction exceeds the paragraph budget");
    byId.set(rule.id, { ...rule, text, provenance: { file, start: begin + 1, end } });
  }
  for (const rule of byId.values()) {
    const seen = new Set([rule.id]);
    for (let id = rule.specializes; id; id = byId.get(id).specializes) {
      if (!byId.has(id) || seen.has(id)) throw new Error("Invalid specialization: " + id);
      seen.add(id);
    }
    for (const id of rule.related ?? []) if (!byId.has(id)) throw new Error("Unknown related instruction: " + id);
  }
  return byId;
}

function matches(fact, selector) {
  return fact && fact.kind === selector.kind &&
    (!selector.name || selector.name.some(name => name === fact.name || name === fact.member)) &&
    (!selector.arg0Contains || fact.arg0?.toLowerCase().includes(selector.arg0Contains.toLowerCase()));
}

function codeFacts(source) {
  const facts = [];
  const imports = new Map();
  for (const statement of source.statements) {
    if (!ts.isImportDeclaration(statement)) continue;
    const bindings = statement.importClause?.namedBindings;
    if (bindings && ts.isNamedImports(bindings)) {
      for (const spec of bindings.elements) {
        imports.set(spec.name.text, { name: (spec.propertyName ?? spec.name).text, from: statement.moduleSpecifier.text });
      }
    }
  }
  function visit(node, parent, scope, symbol) {
    if (ts.isFunctionLike(node)) {
      scope = node;
      symbol = node.name?.getText(source) ?? symbol;
    } else if (ts.isVariableDeclaration(node)) {
      symbol = node.name.getText(source);
    }
    let kind, token, name, member, arg0, from;
    if (ts.isJsxElement(node) || ts.isJsxSelfClosingElement(node)) {
      kind = "jsx";
      token = (node.openingElement ?? node).tagName;
    } else if (ts.isCallExpression(node)) {
      kind = "call";
      token = node.expression;
      if (ts.isPropertyAccessExpression(token)) member = token.name.text;
      if (node.arguments[0] && ts.isStringLiteralLike(node.arguments[0])) arg0 = node.arguments[0].text;
    } else if (ts.isAsExpression(node) || ts.isTypeAssertionExpression(node)) {
      kind = "assertion";
      token = node.type;
    } else if (ts.isCatchClause(node) || ts.isThrowStatement(node)) {
      kind = ts.isCatchClause(node) ? "catch" : "throw";
      token = node.getFirstToken(source);
    }
    if (token) {
      const label = token.end - token.getStart(source) <= 120 ? token.getText(source) : "";
      // Larger callee expressions can include whole callbacks. Only retain a small identifier/path.
      name = /^[\w$.?]+$/.test(label) ? label : member;
      if (ts.isIdentifier(token) && imports.has(token.text)) {
        const binding = imports.get(token.text);
        name = binding.name;
        from = binding.from;
      }
      const offset = (member && ts.isPropertyAccessExpression(token) ? token.name : token).getStart(source);
      const line = source.getLineAndCharacterOfPosition(offset).line + 1;
      const fact = { kind, name, member, arg0, from, line, symbol, parent, scope, children: [] };
      facts.push(fact);
      if (parent) parent.children.push(fact);
      parent = fact;
    }
    ts.forEachChild(node, child => visit(child, parent, scope, symbol));
  }
  visit(source, null, source, undefined);
  return facts;
}

function evidence(fact) {
  const { kind, name, line, symbol, from } = fact;
  return { kind, name, line, symbol, from };
}

function evaluate(fact, rule) {
  if (!matches(fact, rule.at)) return;
  const proof = [{ relation: "at", ...evidence(fact) }];
  if (rule.at.arg0Contains) proof[0].argumentContains = rule.at.arg0Contains;
  if (rule.within) {
    let ancestor = fact.parent;
    while (ancestor && !matches(ancestor, rule.within)) ancestor = ancestor.parent;
    if (!ancestor) return;
    proof.push({ relation: "within", ...evidence(ancestor) });
  }
  if (rule.contains?.length) {
    const descendants = [];
    const todo = [...fact.children];
    while (todo.length) {
      const next = todo.pop();
      if (next.scope !== fact.scope || next.kind === "catch") continue;
      descendants.push(next);
      for (const child of next.children) todo.push(child);
    }
    for (const selector of rule.contains) {
      const match = descendants.find(candidate => matches(candidate, selector));
      if (!match) return;
      proof.push({ relation: "contains", ...evidence(match) });
    }
  }
  return proof;
}

/** Project the catalog onto one immutable source snapshot; reuse it for successive reads. */
export function indexSource({ file, text, catalog }) {
  if (!/\.[cm]?[jt]sx?$/i.test(file)) throw new Error("Expected JavaScript, JSX, TypeScript or TSX");
  const source = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, false);
  const lines = text.split(/\r?\n/);
  const sites = [];
  for (const fact of codeFacts(source)) {
    const matches = [];
    for (const rule of catalog.values()) {
      const proof = evaluate(fact, rule);
      if (proof) matches.push({ rule, proof });
    }
    if (matches.length) sites.push(matches);
  }
  return { file, lines, catalog, sites };
}

export function readRange({ file, lines, catalog, sites }, start, end, limit = 3) {
  if (![start, end, limit].every(Number.isSafeInteger) || start < 1 || start > lines.length ||
      end < start || end - start >= 200 || limit < 1 || limit > 10) {
    throw new Error("Expected a valid 1-based range of up to 200 lines and a limit from 1 to 10");
  }
  end = Math.min(end, lines.length);
  const best = new Map();
  for (const site of sites) {
    const atSite = new Map();
    for (const match of site) {
      if (match.proof.some(p => p.relation !== "within" && p.line >= start && p.line <= end)) {
        atSite.set(match.rule.id, match);
      }
    }
    for (const { rule } of [...atSite.values()]) {
      for (let id = rule.specializes; id; id = catalog.get(id).specializes) atSite.delete(id);
    }
    for (const [id, match] of atSite) {
      if (!best.has(id)) best.set(id, match);
    }
  }
  // Prefer matches corroborated by structural relationships. Ties follow source order.
  const ranked = [...best.values()].sort((a, b) => b.proof.length - a.proof.length);
  const selected = ranked.slice(0, limit);
  return { file, start, end, code: lines.slice(start - 1, end).join("\n"),
    instructions: selected.map(({ rule, proof }) => ({
      id: rule.id, text: rule.text, source: rule.provenance, proof,
      specializes: rule.specializes, related: rule.related?.filter(id => selected.some(m => m.rule.id === id)),
    })), omitted: ranked.length - selected.length };
}

/** Attach guidance to a single code read. Never opens a second copy of the code file. */
export function resolveRead({ file, text, start, end, catalog, limit = 3 }) {
  return readRange(indexSource({ file, text, catalog }), start, end, limit);
}

if (process.argv[1] && pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url) {
  try {
    const [file, range, ...options] = process.argv.slice(2);
    const bounds = /^(\d+)(?:-(\d+))?$/.exec(range ?? "");
    if (!file || !bounds || options.some(o => o !== "--json")) {
      throw new Error("Usage: node scripts/instruction-reader/reader.mjs FILE START[-END] [--json]");
    }
    const result = resolveRead({ file, text: readFileSync(file, "utf8"), start: Number(bounds[1]),
      end: Number(bounds[2] ?? bounds[1]), catalog: loadCatalog() });
    if (options.includes("--json")) console.log(JSON.stringify(result, null, 2));
    else {
      console.log(result.code.split("\n").map((line, i) => (result.start + i) + "  " + line).join("\n"));
      for (const instruction of result.instructions) {
        const why = instruction.proof.map(p => p.relation + " " + (p.name ?? p.kind) + " L" + p.line).join(", ");
        console.log("\n[" + instruction.id + "] " + instruction.text + "\n  " + why + "\n  " +
          instruction.source.file + ":" + instruction.source.start);
      }
    }
  } catch (err) {
    console.error(err.message);
    process.exitCode = 1;
  }
}
