// SPDX-License-Identifier: BSD-2-Clause

import { execFileSync } from "node:child_process";
import { lstat, readFile, readlink } from "node:fs/promises";
import { dirname, join, posix } from "node:path";
import rust from "@ast-grep/lang-rust";
import { Lang, parse, registerDynamicLanguage, type SgNode } from "@ast-grep/napi";

registerDynamicLanguage({ rust });

const sourceRoot = "rust/tessera-order/src";
const engineRoot = `${sourceRoot}/engine`;
const goModule = "github.com/Yikai-Liao/tessera-order/go/tessera";
const goEngine = `${goModule}/internal/engine`;

const safetyLints = new Set([
  "clippy::missing_safety_doc",
  "clippy::undocumented_unsafe_blocks",
  "unsafe_op_in_unsafe_fn",
]);
// These groups suppress warnings or include a protected safety lint.
const broadLintGroups = new Set([
  "clippy::all",
  "clippy::restriction",
  "clippy::style",
  "rust_2024_compatibility",
  "warnings",
]);
const localLintScopes = new Set([
  "expression_statement",
  "function_item",
  "function_signature_item",
  "let_declaration",
]);
const bootstrapNames = ["ci_changes", "check-dco", "verify_dependabot", "check_pr_title"];
const bootstrapScripts = new Set(bootstrapNames.map((name) => `.github/scripts/${name}.ts`));
const plotBrowserPackages = new Set([
  "@observablehq/plot",
  "linkedom/worker",
  "string-pixel-width",
]);
const cLeadingComments =
  /^(?:\uFEFF)?(?:#!\/[^\n]*\n)?(?:\s*(?:\/\/[^\n]*(?:\n|$)|\/\*[\s\S]*?\*\/))*/;
const cssLeadingComments = /^(?:\uFEFF)?(?:\s*\/\*[\s\S]*?\*\/)*/;
const htmlLeadingComments = /^(?:\uFEFF)?(?:\s*<!--[\s\S]*?-->)*/;
const shellLeadingComments = /^(?:\uFEFF)?(?:\s*#[^\n]*(?:\n|$))*/;
const clauseckerFiles = new Set([`${engineRoot}/block.rs`, "go/tessera/internal/engine/block.go"]);
export const CLAUSECKER_NOTICE = [
  "Copyright (c) 2025, 2026 Robert Clausecker <clausecker@zib.de>",
  "Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:",
  "1. Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.",
  "2. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.",
  'THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.',
].join(" ");
const canonicalSymlinks: [string, string][] = [
  ["CLAUDE.md", "AGENTS.md"],
  ["go/CLAUDE.md", "AGENTS.md"],
  ["rust/tessera-order/README.md", "../../README.md"],
  ["rust/tessera-order/LICENSE", "../../LICENSE"],
];

const isComment = (node: SgNode) =>
  node.kind() === "line_comment" || node.kind() === "block_comment";

function syntaxText(node: SgNode): string {
  if (isComment(node)) return "";
  if (node.isLeaf()) return node.text().replace(/^r#/, "");
  return node.children().map(syntaxText).join("");
}

// Follow the source of each import, including grouped and aliased imports.
function usePaths(node: SgNode): string[] {
  switch (node.kind()) {
    case "use_as_clause":
      return usePaths(node.field("path")!);
    case "use_list":
      return node
        .namedChildren()
        .filter((child) => !isComment(child))
        .flatMap(usePaths);
    case "scoped_use_list": {
      const prefix = node.field("path");
      return usePaths(node.field("list")!).map((p) => `${prefix ? syntaxText(prefix) : ""}::${p}`);
    }
    default:
      return [syntaxText(node)];
  }
}

function usesAdapters(node: SgNode, path: string, moduleDepth: number): boolean {
  const parts = path.split("::");
  if (parts.at(-1) === "self" && parts.length > 1) parts.pop();
  const anchor = parts[0];
  let rootIndex = 1;
  if (anchor !== "crate") {
    if (anchor !== "super" && anchor !== "self") return false;
    rootIndex = anchor === "self" ? 1 : 0;
    const firstParent = rootIndex;
    while (parts[rootIndex] === "super") rootIndex += 1;
    const inlineDepth = node.ancestors().filter((parent) => parent.kind() === "mod_item").length;
    if (rootIndex - firstParent !== moduleDepth + inlineDepth) return false;
  }
  const fromRoot = parts[rootIndex];
  return fromRoot === undefined || fromRoot === "*" || fromRoot === "algorithms";
}

const privateVisibility = new Set(["", "pub(self)", "pub(inself)"]);
const facadePrivateVisibility = new Set([...privateVisibility, "pub(incrate::engine)"]);

function visibility(node: SgNode): string {
  const modifier = node.children().find((child) => child.kind() === "visibility_modifier");
  return modifier ? syntaxText(modifier) : "";
}

function attributeArguments(tree: SgNode): SgNode[][] {
  const args: SgNode[][] = [[]];
  for (const token of tree.children().slice(1, -1)) {
    if (token.kind() === ",") args.push([]);
    else if (!isComment(token)) args.at(-1)!.push(token);
  }
  return args;
}

// cfg_attr's first argument is its predicate; the rest are attributes, including nested cfg_attr.
function lintSuppressions(tokens: SgNode[]): SgNode[][][] {
  const [name, tree] = tokens;
  if (tree?.kind() !== "token_tree") return [];
  const head = syntaxText(name);
  if (head === "allow" || head === "expect") return [attributeArguments(tree)];
  return head === "cfg_attr" ? attributeArguments(tree).slice(1).flatMap(lintSuppressions) : [];
}

function hasReason(args: SgNode[][]): boolean {
  return args.some(
    ([name, equals, value]) =>
      name &&
      syntaxText(name) === "reason" &&
      equals?.kind() === "=" &&
      (value?.kind() === "string_literal" || value?.kind() === "raw_string_literal") &&
      value.namedChildren().some((c) => c.kind() === "string_content" && c.text().trim()),
  );
}

function hasLocalLintScope(attribute: SgNode): boolean {
  if (attribute.kind() === "inner_attribute_item") return false;
  const [target, following] = attribute
    .nextAll()
    .filter((node) => node.isNamed() && !isComment(node) && node.kind() !== "attribute_item");
  if (!target) return false;
  const kind = String(target.kind());
  // A block tail is a bare expression sibling; a final declaration remains an item.
  return (
    localLintScopes.has(kind) ||
    (attribute.parent()?.kind() === "block" &&
      !following &&
      kind !== "ERROR" &&
      !/_(item|declaration|definition|statement)$/.test(kind))
  );
}

/** Check the library's source boundaries and the scope of safety-lint exceptions. */
export function checkRustSource(path: string, source: string): string[] {
  const root = parse("rust", source).root();
  const diagnostics = new Set<string>();
  const facade = path === `${engineRoot}/mod.rs` || path === `${engineRoot}.rs`;
  const engine = facade || path.startsWith(`${engineRoot}/`);
  const report = (node: SgNode, rule: string, message: string) => {
    const { line, column } = node.range().start;
    diagnostics.add(`${path}:${line + 1}:${column + 1} [${rule}] ${message}`);
  };

  if (path === `${sourceRoot}/lib.rs`) {
    for (const item of root.namedChildren())
      if (
        item.kind() === "mod_item" &&
        syntaxText(item.field("name")!) === "engine" &&
        !privateVisibility.has(visibility(item))
      )
        report(item, "engine-boundary", "Keep the engine module private to the library.");
  }

  if (facade) {
    for (const item of root.namedChildren()) {
      if (facadePrivateVisibility.has(visibility(item))) continue;
      if (item.kind() === "use_declaration") {
        for (const origin of usePaths(item.field("argument")!))
          if (origin.endsWith("*"))
            report(item, "engine-boundary", `Name each engine export instead of ${origin}.`);
      } else if (item.kind() !== "mod_item" || syntaxText(item.field("name")!) !== "thresholds") {
        report(item, "engine-boundary", "Keep engine modules private and expose via the facade.");
      }
    }
  }

  if (path === `${engineRoot}/workspace.rs` || path === `${engineRoot}/refine.rs`) {
    for (const item of root.namedChildren())
      if (
        item.kind() === "struct_item" &&
        syntaxText(item.field("name")!) === "Workspace" &&
        visibility(item) !== "pub(incrate::engine)"
      )
        report(item, "engine-boundary", "Scope the Workspace type to crate::engine.");
  }

  if (engine) {
    const depth = path
      .slice(sourceRoot.length + 1)
      .replace(/\/mod\.rs$/, "")
      .split("/").length;
    const kinds = ["use_declaration", "scoped_identifier", "scoped_type_identifier"];
    for (const node of root.findAll({ rule: { any: kinds.map((kind) => ({ kind })) } })) {
      const isUse = node.kind() === "use_declaration";
      const parentKind = node.parent()?.kind();
      if (
        !isUse &&
        (parentKind === "scoped_identifier" ||
          parentKind === "scoped_type_identifier" ||
          node.ancestors().some((parent) => parent.kind() === "use_declaration"))
      )
        continue;
      const refs = isUse ? usePaths(node.field("argument")!) : [syntaxText(node)];
      if (refs.some((ref) => usesAdapters(node, ref, depth)))
        report(node, "engine-boundary", "Do not use algorithm adapters or import the crate root.");
    }
  }

  const attrKinds = [{ kind: "attribute_item" }, { kind: "inner_attribute_item" }];
  for (const node of root.findAll({ rule: { any: attrKinds } })) {
    const attribute = node.namedChildren().find((child) => child.kind() === "attribute")!;
    for (const args of lintSuppressions(attribute.children().filter((c) => !isComment(c)))) {
      const names = args.map((arg) => arg.map(syntaxText).join(""));
      const group = names.find((name) => broadLintGroups.has(name));
      if (group)
        report(node, "safety-lint-scope", `Name individual lints instead of suppressing ${group}.`);
      if (names.some((n) => safetyLints.has(n)) && (!hasLocalLintScope(node) || !hasReason(args)))
        report(node, "safety-lint-scope", "Safety-lint exceptions need local scope and a reason.");
    }
  }
  return [...diagnostics];
}

/** Check Go module dependencies, portable SIMD rules and unsafe restrictions. */
export function checkGoSource(path: string, source: string): string[] {
  const diagnostics = new Set<string>();
  const inGo = path.startsWith("go/");
  const inTessera = path.startsWith("go/tessera/");
  const inEngine = path.startsWith("go/tessera/internal/engine/");
  const at = (index: number) => {
    const lines = source.slice(0, index).split("\n");
    return `${path}:${lines.length}:${lines.at(-1)!.length + 1}`;
  };
  const uncommented = source.replace(
    /\/\/[^\n]*|\/\*[\s\S]*?\*\/|`[^`]*`|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/g,
    (m, offset: number) => {
      if (inTessera && /^\/\/go:linkname(?:\s|$)/.test(m))
        diagnostics.add(`${at(offset)} [go-unsafe] Do not use //go:linkname.`);
      return m.startsWith("//") || m.startsWith("/*") ? m.replace(/[^\n]/g, " ") : m;
    },
  );
  const code = uncommented.replace(
    /`[^`]*`|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|\bimport\s*(?:\(([^)]*)\)|([^\n;]+))/g,
    (m, group: string | undefined, single: string | undefined, offset: number) => {
      const body = group ?? single;
      if (body !== undefined) {
        const base = offset + m.indexOf(body);
        for (const spec of body.matchAll(
          /(?:^|[;\n])\s*([^\s"`]+)?\s*("((?:\\.|[^"\\])*)"|`([^`]*)`)/g,
        )) {
          const [, alias, , quoted, raw] = spec;
          const target = raw ?? decodeEscapes(quoted!, "go");
          const pos = at(base + spec.index!);
          if (inGo && (target === "simd/archsimd" || target.startsWith("simd/archsimd/")))
            diagnostics.add(`${pos} [go-simd] Use portable simd instead of simd/archsimd.`);
          const badEngineImport =
            target === goModule ||
            (target.startsWith(`${goModule}/`) &&
              target !== goEngine &&
              !target.startsWith(`${goEngine}/`));
          if (inEngine && badEngineImport)
            diagnostics.add(`${pos} [go-boundary] Engine packages must not import ${goModule}.`);
          else if (
            inTessera &&
            !path.endsWith("_test.go") &&
            target.split("/")[0].includes(".") &&
            target !== goEngine
          )
            diagnostics.add(`${pos} [go-boundary] Import only Go stdlib or ${goEngine}.`);
          if (inTessera && target === "unsafe" && alias)
            diagnostics.add(`${pos} [go-unsafe] Do not alias or dot-import unsafe.`);
        }
      }
      return m.replace(/[^\n]/g, " ");
    },
  );
  if (inTessera) {
    for (const m of code.matchAll(/(?<!\.\s*)\bunsafe\s*\.\s*([A-Za-z_]\w*)/g))
      if (m[1] !== "Sizeof")
        diagnostics.add(`${at(m.index!)} [go-unsafe] Only unsafe.Sizeof is permitted.`);
  }
  return [...diagnostics];
}

function decodeEscapes(body: string, language: "go" | "ts"): string {
  if (language === "go") {
    return body.replace(
      /\\(?:x([0-9a-fA-F]{2})|U([0-9a-fA-F]{8})|u([0-9a-fA-F]{4})|([0-7]{3})|([abfnrtv])|([\s\S]))/g,
      (_, hex?: string, u32?: string, u16?: string, oct?: string, ctrl?: string, ch?: string) => {
        if (hex !== undefined) return String.fromCharCode(Number.parseInt(hex, 16));
        if (u32 !== undefined) {
          const cp = Number.parseInt(u32, 16);
          return cp <= 0x10ffff ? String.fromCodePoint(cp) : "";
        }
        if (u16 !== undefined) return String.fromCharCode(Number.parseInt(u16, 16));
        if (oct !== undefined) return String.fromCharCode(Number.parseInt(oct, 8));
        if (ctrl !== undefined)
          return { a: "\x07", b: "\b", f: "\f", n: "\n", r: "\r", t: "\t", v: "\v" }[ctrl]!;
        return ch ?? "";
      },
    );
  }
  return body.replace(
    /\\(?:\r\n|[\r\n\u2028\u2029]|x([0-9a-fA-F]{2})|u\{([0-9a-fA-F]+)\}|u([0-9a-fA-F]{4})|([0-7]{1,3})|([bfnrtv])|([\s\S]))/g,
    (_, hex?: string, brace?: string, u16?: string, oct?: string, ctrl?: string, ch?: string) => {
      if (hex !== undefined) return String.fromCharCode(Number.parseInt(hex, 16));
      if (brace !== undefined) {
        const cp = Number.parseInt(brace, 16);
        return cp <= 0x10ffff ? String.fromCodePoint(cp) : "";
      }
      if (u16 !== undefined) return String.fromCharCode(Number.parseInt(u16, 16));
      if (oct !== undefined) return String.fromCharCode(Number.parseInt(oct, 8));
      if (ctrl !== undefined)
        return { b: "\b", f: "\f", n: "\n", r: "\r", t: "\t", v: "\v" }[ctrl]!;
      return ch ?? "";
    },
  );
}
function isTypeOnlyImport(node: SgNode): boolean {
  if (node.children().some((c) => c.kind() === "type")) return true;
  const clause = node.children().find((c) => /^(import|export)_clause$/.test(String(c.kind())));
  if (
    !clause ||
    clause.children().some((c) => c.kind() === "identifier" || c.kind() === "namespace_import")
  )
    return false;
  const specs = clause.findAll({
    rule: { any: [{ kind: "import_specifier" }, { kind: "export_specifier" }] },
  });
  return specs.length > 0 && specs.every((s) => s.children().some((c) => c.kind() === "type"));
}

function stringLiteralValue(node: SgNode | null | undefined): string | undefined {
  if (!node) return undefined;
  if (node.kind() === "string") return decodeEscapes(node.text().slice(1, -1), "ts");
  if (
    node.kind() === "template_string" &&
    !node.namedChildren().some((c) => c.kind() === "template_substitution")
  )
    return decodeEscapes(node.text().slice(1, -1).replace(/\r\n/g, "\n"), "ts");
  return undefined;
}

function tsImports(source: string) {
  const any = [
    { kind: "import_statement" },
    { kind: "export_statement" },
    { kind: "call_expression" },
  ];
  const out: { specifier: string; runtime: boolean; loc: string }[] = [];
  for (const node of parse(Lang.TypeScript, source).root().findAll({ rule: { any } })) {
    const { line, column } = node.range().start;
    const loc = `${line + 1}:${column + 1}`;
    if (node.kind() === "call_expression") {
      const fn = node.field("function");
      const specifier = stringLiteralValue(node.field("arguments")?.namedChildren()[0]);
      if ((fn?.kind() !== "import" && fn?.text() !== "require") || specifier === undefined)
        continue;
      const inType = node
        .ancestors()
        .some((a) => /type_alias|interface|type_annotation/.test(String(a.kind())));
      out.push({ specifier, runtime: !inType, loc });
    } else {
      const specifier = stringLiteralValue(node.field("source"));
      if (specifier !== undefined) out.push({ specifier, runtime: !isTypeOnlyImport(node), loc });
    }
  }
  return out;
}

function resolveTsTarget(
  dir: string,
  specifier: string,
  has: (path: string) => boolean,
): string | undefined {
  const base = posix.normalize(posix.join(dir, specifier));
  const candidates = [base];
  if (/\.[cm]?js$/.test(base)) {
    const stem = base.slice(0, -2);
    candidates.push(`${stem}ts`);
    if (base.endsWith(".js")) candidates.push(`${stem}tsx`);
  } else if (base.endsWith(".jsx")) {
    candidates.push(`${base.slice(0, -3)}tsx`);
  } else {
    candidates.push(
      `${base}.ts`,
      `${base}.mts`,
      `${base}.cts`,
      `${base}/index.ts`,
      `${base}/index.mts`,
      `${base}/index.cts`,
    );
  }
  return candidates.find(has);
}

const isRelative = (specifier: string) => /^\.\.?(?:\/|$)/.test(specifier);

/** Check TypeScript boundaries (plot isolation, bootstrap scripts) and runtime import cycles. */
export function checkTypeScriptGraph(files: ReadonlyMap<string, string>): string[] {
  const diagnostics = new Set<string>();
  const parsed = new Map(
    [...files].sort(([a], [b]) => a.localeCompare(b)).map(([p, src]) => [p, tsImports(src)]),
  );
  const bootstrap = new Set([...bootstrapScripts].filter((p) => parsed.has(p)));
  const queue = [...bootstrap];
  for (const path of queue)
    for (const { specifier } of parsed.get(path) ?? []) {
      if (!isRelative(specifier)) continue;
      const target = resolveTsTarget(posix.dirname(path), specifier, (p) => parsed.has(p));
      if (target && !bootstrap.has(target)) {
        bootstrap.add(target);
        queue.push(target);
      }
    }
  const edges = new Map<string, { target: string; loc: string }[]>();
  for (const [path, imports] of parsed) {
    const dir = posix.dirname(path);
    const local: { target: string; loc: string }[] = [];
    for (const { specifier, runtime, loc } of imports) {
      if (path.startsWith("bench/plot/") && !path.endsWith(".test.ts")) {
        const ok = isRelative(specifier)
          ? posix.normalize(posix.join(dir, specifier)).startsWith("bench/plot/")
          : plotBrowserPackages.has(specifier);
        if (!ok) diagnostics.add(`${path}:${loc} [plot-boundary] Disallowed import ${specifier}.`);
      }
      if (bootstrap.has(path)) {
        const resolved = posix.normalize(posix.join(dir, specifier));
        const sibling =
          isRelative(specifier) && /^\.github\/scripts\/[^/]+\.(?:[cm]?ts|[cm]?js)$/.test(resolved);
        if (!specifier.startsWith("node:") && !sibling)
          diagnostics.add(`${path}:${loc} [bootstrap-boundary] Disallowed import ${specifier}.`);
      }
      // Type-only imports are erased before evaluation; check runtime edges for cycles.
      if (runtime && isRelative(specifier)) {
        const target = resolveTsTarget(dir, specifier, (c) => files.has(c));
        if (target) local.push({ target, loc });
      }
    }
    edges.set(path, local);
  }
  const state = new Map<string, 1 | 2>();
  const seen = new Set<string>();
  const visit = (node: string, stack: string[]) => {
    state.set(node, 1);
    for (const { target, loc } of edges.get(node) ?? []) {
      if (state.get(target) === 1) {
        const ring = stack.slice(stack.indexOf(target));
        const i = ring.indexOf([...ring].sort()[0]);
        const key = [...ring.slice(i), ...ring.slice(0, i)].join(" -> ");
        if (!seen.has(key)) {
          seen.add(key);
          diagnostics.add(
            `${node}:${loc} [ts-cycle] Circular import ${ring.join(" -> ")} -> ${target}.`,
          );
        }
      } else if (!state.has(target)) visit(target, [...stack, target]);
    }
    state.set(node, 2);
  };
  for (const path of edges.keys()) if (!state.has(path)) visit(path, [path]);
  return [...diagnostics];
}

function normalizedComments(source: string): string {
  const chunks: string[] = [];
  const token =
    /\/\/([^\n]*)|\/\*([\s\S]*?)\*\/|b?r(#*)"[\s\S]*?"\3|`[^`]*`|b?"(?:\\.|[^"\\])*"|b?'(?:\\[^'\n]+|[^'\\\n])'/g;
  for (const match of source.matchAll(token)) {
    if (match[1] !== undefined) chunks.push(match[1]);
    else if (match[2] !== undefined) chunks.push(match[2].replace(/^\s*\*/gm, " "));
  }
  return chunks.join(" ").replace(/\s+/g, " ").trim();
}

function leadingCommentPattern(path: string): RegExp {
  if (path.endsWith(".sh") || /(?:^|\/)Dockerfile$/.test(path)) return shellLeadingComments;
  if (path.endsWith(".vue")) return htmlLeadingComments;
  if (path.endsWith(".css")) return cssLeadingComments;
  return cLeadingComments;
}

/** Check leading SPDX headers and upstream Clausecker BSD-2-Clause notices. */
export function checkLicenseHeader(path: string, source: string): string[] {
  const out: string[] = [];
  if (
    !leadingCommentPattern(path).exec(source)![0].includes("SPDX-License-Identifier: BSD-2-Clause")
  )
    out.push(`${path}:1:1 [license-header] Missing leading SPDX-License-Identifier: BSD-2-Clause.`);
  if (clauseckerFiles.has(path) && !normalizedComments(source).includes(CLAUSECKER_NOTICE))
    out.push(`${path}:1:1 [license-header] Retain Clausecker's complete BSD-2-Clause notice.`);
  return out;
}

/** Check canonical repository symlinks and their exact relative targets. */
export async function checkSymlinks(root = "."): Promise<string[]> {
  const out: string[] = [];
  for (const [link, expected] of canonicalSymlinks) {
    const full = join(root, link);
    const stat = await lstat(full).catch(() => null);
    const targetStat = await lstat(join(dirname(full), expected)).catch(() => null);
    const ok =
      Boolean(stat?.isSymbolicLink()) && (await readlink(full)) === expected && targetStat !== null;
    if (!ok) out.push(`${link}:1:1 [symlink] Expected symbolic link to ${expected}.`);
  }
  return out;
}

const gitList = (...args: string[]) =>
  execFileSync("git", ["ls-files", "-z", ...args], { encoding: "utf8" })
    .split("\0")
    .filter(Boolean);

export async function checkRepository(): Promise<string[]> {
  const tracked = new Set(gitList("--cached"));
  const sourceRe = /\.(rs|go|[cm]?ts|[cm]?js|c|cpp|h|sh|vue|css)$|(?:^|\/)Dockerfile$/;
  const paths = [...new Set(gitList("--cached", "--others", "--exclude-standard"))].filter((p) =>
    sourceRe.test(p),
  );
  const tsFiles = new Map<string, string>();
  const diagnostics: string[] = [];
  await Promise.all(
    paths.map(async (path) => {
      const source = await readFile(path, "utf8").catch((err: NodeJS.ErrnoException) => {
        if (err.code === "ENOENT") return null; // deleted in the worktree
        throw err;
      });
      if (source === null) return;
      if (tracked.has(path)) diagnostics.push(...checkLicenseHeader(path, source));
      if (path.startsWith(`${sourceRoot}/`) && path.endsWith(".rs"))
        diagnostics.push(...checkRustSource(path, source));
      if (/^(go|bench\/go)\/.*\.go$/.test(path)) diagnostics.push(...checkGoSource(path, source));
      if (/^(bench|tools|docs\/\.vitepress|\.github\/scripts)\/.*\.[cm]?ts$/.test(path))
        tsFiles.set(path, source);
    }),
  );
  diagnostics.push(...checkTypeScriptGraph(tsFiles), ...(await checkSymlinks(".")));
  return [...new Set(diagnostics)].sort();
}

if (import.meta.main) {
  const diagnostics = await checkRepository();
  if (diagnostics.length) {
    console.error(diagnostics.join("\n"));
    process.exitCode = 1;
  } else console.log("Architecture policies passed.");
}
