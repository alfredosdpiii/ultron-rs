import fs from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";

function loadTypeScript() {
  const roots = [
    import.meta.url,
    process.env.ULTRON_UI_TOOLS_NODE_MODULES
      ? path.join(process.env.ULTRON_UI_TOOLS_NODE_MODULES, "_")
      : null,
    process.env.ULTRON_UI_TOOLS_DIR
      ? path.join(process.env.ULTRON_UI_TOOLS_DIR, "node_modules", "_")
      : null,
  ].filter(Boolean);
  for (const base of roots) {
    try {
      return createRequire(base)("typescript");
    } catch (err) {
      if (err?.code !== "MODULE_NOT_FOUND") {
        throw err;
      }
    }
  }
  throw new Error(
    "Unable to resolve typescript; set ULTRON_UI_TOOLS_DIR or ULTRON_UI_TOOLS_NODE_MODULES",
  );
}

const ts = loadTypeScript();

const ROUTER_CALL_NAMES = new Set([
  "createBrowserRouter",
  "createHashRouter",
  "createMemoryRouter",
]);

const REDIRECT_CALL_NAMES = new Set(["redirect", "redirectDocument"]);

const RENDERABLE_ROUTE_PROPS = new Set(["element", "Component", "lazy"]);

const IGNORED_DIRS = new Set([
  "node_modules",
  "dist",
  "build",
  ".git",
  ".next",
  "coverage",
  ".turbo",
  ".cache",
  "out",
  "target",
]);

const SOURCE_EXTENSIONS = [".tsx", ".ts", ".jsx", ".js", ".mts", ".mjs"];

const SCRIPT_KIND_BY_EXT = {
  ".tsx": ts.ScriptKind.TSX,
  ".ts": ts.ScriptKind.TS,
  ".mts": ts.ScriptKind.TS,
  ".jsx": ts.ScriptKind.JSX,
  ".js": ts.ScriptKind.JS,
  ".mjs": ts.ScriptKind.JS,
};

const ROUTER_HINT_TOKENS = [
  "createBrowserRouter",
  "createHashRouter",
  "createMemoryRouter",
  "createRoutesFromElements",
  "<Routes",
];

function fileMayContainRouter(sourceText) {
  return ROUTER_HINT_TOKENS.some((token) => sourceText.includes(token));
}

export function normalizeRoutePath(rawPath) {
  if (!rawPath || rawPath === "/") {
    return "/";
  }
  const trimmed = String(rawPath).trim();
  if (!trimmed || trimmed === "/") {
    return "/";
  }

  const resolved = [];
  for (const segment of trimmed.split("/")) {
    if (!segment || segment === ".") {
      continue;
    }
    if (segment === "..") {
      resolved.pop();
      continue;
    }
    resolved.push(segment);
  }
  return resolved.length === 0 ? "/" : `/${resolved.join("/")}`;
}

export function joinRoutePath(parentPath, childPath) {
  const base = normalizeRoutePath(parentPath);
  if (childPath === undefined || childPath === null || childPath === "") {
    return base;
  }

  const trimmed = String(childPath).trim();
  if (!trimmed) {
    return base;
  }
  if (trimmed.startsWith("/")) {
    return normalizeRoutePath(trimmed);
  }

  const combined = base === "/" ? `/${trimmed}` : `${base}/${trimmed}`;
  return normalizeRoutePath(combined);
}

export function extractRouteParams(routePath) {
  const params = [];
  for (const segment of normalizeRoutePath(routePath).split("/")) {
    if (!segment.startsWith(":")) {
      continue;
    }
    const cleaned = segment.slice(1).replace(/\?$/, "");
    if (cleaned) {
      params.push(cleaned);
    }
  }
  return params;
}

function normalizeParamKey(name) {
  return name.toLowerCase().replace(/[^a-z0-9]/g, "");
}

function lookupParamValue(paramName, params) {
  if (!params || typeof params !== "object") {
    return undefined;
  }
  if (Object.hasOwn(params, paramName) && params[paramName] != null) {
    return String(params[paramName]);
  }

  const target = normalizeParamKey(paramName);
  for (const [key, value] of Object.entries(params)) {
    if (value != null && normalizeParamKey(key) === target) {
      return String(value);
    }
  }
  return undefined;
}

export function materializeRoutePath(routePath, params = {}) {
  const normalized = normalizeRoutePath(routePath);
  const missingParams = [];
  const resolvedSegments = [];

  for (const segment of normalized.split("/")) {
    if (!segment) {
      continue;
    }
    if (!segment.startsWith(":")) {
      resolvedSegments.push(segment);
      continue;
    }

    const paramName = segment.slice(1).replace(/\?$/, "");
    const matched = lookupParamValue(paramName, params);
    if (matched !== undefined && matched.length > 0) {
      resolvedSegments.push(encodeURIComponent(matched));
      continue;
    }
    missingParams.push(paramName);
    resolvedSegments.push("1");
  }

  const resolvedPath =
    resolvedSegments.length === 0 ? "/" : `/${resolvedSegments.join("/")}`;

  return {
    resolvedPath,
    missingParams,
    usedFallback: missingParams.length > 0,
  };
}

function isSourceFile(fileName) {
  if (
    fileName.endsWith(".d.ts") ||
    /\.test\.[^.]+$/.test(fileName) ||
    /\.spec\.[^.]+$/.test(fileName)
  ) {
    return false;
  }
  return SOURCE_EXTENSIONS.some((ext) => fileName.endsWith(ext));
}

function walkSourceFiles(rootDir) {
  const srcDir = path.join(rootDir, "src");
  const hasSrcDir = fs.existsSync(srcDir) && fs.statSync(srcDir).isDirectory();
  const scanStart = hasSrcDir ? srcDir : rootDir;
  const results = [];
  const stack = [scanStart];

  while (stack.length > 0) {
    const current = stack.pop();
    const entries = fs.readdirSync(current, { withFileTypes: true });
    for (const entry of entries) {
      if (entry.isDirectory()) {
        if (!IGNORED_DIRS.has(entry.name) && !entry.name.startsWith(".")) {
          stack.push(path.join(current, entry.name));
        }
        continue;
      }
      if (entry.isFile() && isSourceFile(entry.name)) {
        results.push(path.join(current, entry.name));
      }
    }
  }

  results.sort((left, right) => {
    const relLeft = path.relative(rootDir, left).split(path.sep).join("/");
    const relRight = path.relative(rootDir, right).split(path.sep).join("/");
    return relLeft.localeCompare(relRight);
  });
  return results;
}

function unwrapExpression(node) {
  let current = node;
  while (current) {
    if (
      ts.isParenthesizedExpression(current) ||
      ts.isAsExpression(current) ||
      ts.isSatisfiesExpression(current) ||
      ts.isTypeAssertionExpression(current) ||
      ts.isNonNullExpression(current)
    ) {
      current = current.expression;
      continue;
    }
    break;
  }
  return current;
}

function getPropertyKeyName(propName) {
  if (
    ts.isIdentifier(propName) ||
    ts.isStringLiteral(propName) ||
    ts.isNumericLiteral(propName)
  ) {
    return propName.text;
  }
  return null;
}

function isInsideRoot(rootRealPath, candidatePath) {
  const rel = path.relative(rootRealPath, candidatePath);
  return rel !== "" && !rel.startsWith("..") && !path.isAbsolute(rel);
}

function resolveImportFile(fromFile, specifier, rootRealPath, warnings) {
  if (!specifier.startsWith(".")) {
    return null;
  }

  const baseDir = path.dirname(fromFile);
  const rawTarget = path.resolve(baseDir, specifier);
  const candidates = [rawTarget];

  for (const ext of SOURCE_EXTENSIONS) {
    candidates.push(`${rawTarget}${ext}`);
    candidates.push(path.join(rawTarget, `index${ext}`));
  }

  for (const candidate of candidates) {
    if (!fs.existsSync(candidate) || !fs.statSync(candidate).isFile()) {
      continue;
    }
    const realCandidate = fs.realpathSync(candidate);
    if (!isInsideRoot(rootRealPath, realCandidate)) {
      warnings.push(`Blocked route import outside root: ${specifier}`);
      return null;
    }
    return realCandidate;
  }

  if (!isInsideRoot(rootRealPath, rawTarget)) {
    warnings.push(`Blocked route import outside root: ${specifier}`);
  }
  return null;
}

function collectModuleSymbols(sourceFile) {
  const bindings = new Map();
  const imports = new Map();

  for (const stmt of sourceFile.statements) {
    if (ts.isVariableStatement(stmt)) {
      for (const decl of stmt.declarationList.declarations) {
        if (ts.isIdentifier(decl.name) && decl.initializer) {
          bindings.set(decl.name.text, decl.initializer);
        }
      }
      continue;
    }

    if (ts.isExportAssignment(stmt) && !stmt.isExportEquals) {
      bindings.set("default", stmt.expression);
      continue;
    }

    if (!ts.isImportDeclaration(stmt) || !ts.isStringLiteral(stmt.moduleSpecifier)) {
      continue;
    }
    const clause = stmt.importClause;
    if (!clause) {
      continue;
    }

    const specifier = stmt.moduleSpecifier.text;
    if (clause.name) {
      imports.set(clause.name.text, { specifier, importedName: "default" });
    }
    if (clause.namedBindings && ts.isNamedImports(clause.namedBindings)) {
      for (const elem of clause.namedBindings.elements) {
        const importedName = elem.propertyName ? elem.propertyName.text : elem.name.text;
        imports.set(elem.name.text, { specifier, importedName });
      }
    }
  }

  return { bindings, imports };
}

function parseModule(filePath, rootRealPath, cache) {
  const cached = cache.get(filePath);
  if (cached) {
    return cached;
  }

  const content = fs.readFileSync(filePath, "utf8");
  const ext = path.extname(filePath);
  const scriptKind = SCRIPT_KIND_BY_EXT[ext] ?? ts.ScriptKind.TSX;
  const sourceFile = ts.createSourceFile(
    filePath,
    content,
    ts.ScriptTarget.Latest,
    true,
    scriptKind,
  );

  const { bindings, imports } = collectModuleSymbols(sourceFile);
  const relPath = path.relative(rootRealPath, filePath).split(path.sep).join("/");
  const mod = { filePath, relPath, sourceFile, bindings, imports };

  cache.set(filePath, mod);
  return mod;
}

function resolveExpression(expr, mod, ctx, depth = 0) {
  if (!expr || depth > 10) {
    return { node: expr, mod };
  }

  const unwrapped = unwrapExpression(expr);
  if (!ts.isIdentifier(unwrapped)) {
    return { node: unwrapped, mod };
  }

  const name = unwrapped.text;
  const localBinding = mod.bindings.get(name);
  if (localBinding) {
    return resolveExpression(localBinding, mod, ctx, depth + 1);
  }

  const importEntry = mod.imports.get(name);
  if (!importEntry) {
    return { node: unwrapped, mod };
  }

  const targetFile = resolveImportFile(
    mod.filePath,
    importEntry.specifier,
    ctx.rootRealPath,
    ctx.warnings,
  );
  if (!targetFile) {
    ctx.warnings.push(`Unresolved imported route symbol ${name} from ${importEntry.specifier}`);
    return { node: unwrapped, mod };
  }

  const visitKey = `${targetFile}::${importEntry.importedName}`;
  if (ctx.visiting.has(visitKey)) {
    ctx.warnings.push(`Circular route import skipped: ${importEntry.specifier}`);
    return { node: null, mod };
  }

  ctx.visiting.add(visitKey);
  try {
    const targetMod = parseModule(targetFile, ctx.rootRealPath, ctx.moduleCache);
    const exportedExpr = targetMod.bindings.get(importEntry.importedName);
    if (!exportedExpr) {
      return { node: null, mod: targetMod };
    }
    return resolveExpression(exportedExpr, targetMod, ctx, depth + 1);
  } finally {
    ctx.visiting.delete(visitKey);
  }
}

function findObjectProperty(objLiteral, targetName) {
  for (const prop of objLiteral.properties) {
    if (!ts.isPropertyAssignment(prop)) {
      continue;
    }
    if (getPropertyKeyName(prop.name) === targetName) {
      return prop.initializer;
    }
  }
  return null;
}

function evalStringValue(expr, mod, ctx, depth = 0) {
  if (!expr || depth > 8) {
    return null;
  }

  const { node, mod: targetMod } = resolveExpression(expr, mod, ctx, depth);
  if (!node) {
    return null;
  }
  if (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node)) {
    return node.text;
  }

  if (ts.isPropertyAccessExpression(node)) {
    const base = resolveExpression(node.expression, targetMod, ctx, depth + 1);
    if (base.node && ts.isObjectLiteralExpression(base.node)) {
      const prop = findObjectProperty(base.node, node.name.text);
      if (prop) {
        return evalStringValue(prop, base.mod, ctx, depth + 1);
      }
    }
  }

  if (ts.isBinaryExpression(node) && node.operatorToken.kind === ts.SyntaxKind.PlusToken) {
    const left = evalStringValue(node.left, targetMod, ctx, depth + 1);
    const right = evalStringValue(node.right, targetMod, ctx, depth + 1);
    if (left !== null && right !== null) {
      return left + right;
    }
  }

  return null;
}

function formatSourceLoc(mod, node) {
  const position = node.getStart(mod.sourceFile);
  const { line } = mod.sourceFile.getLineAndCharacterOfPosition(position);
  return `${mod.relPath}:${line + 1}`;
}

function getJsxTagName(tagName) {
  if (ts.isIdentifier(tagName)) {
    return tagName.text;
  }
  if (ts.isPropertyAccessExpression(tagName)) {
    return tagName.name.text;
  }
  return "";
}

function getJsxAttributeValue(attributes, attrName, mod, ctx) {
  for (const prop of attributes.properties) {
    if (!ts.isJsxAttribute(prop) || prop.name.text !== attrName) {
      continue;
    }
    if (!prop.initializer) {
      return true;
    }
    if (ts.isStringLiteral(prop.initializer)) {
      return prop.initializer.text;
    }
    if (ts.isJsxExpression(prop.initializer) && prop.initializer.expression) {
      return evalStringValue(prop.initializer.expression, mod, ctx);
    }
  }
  return undefined;
}

function extractNavigateRedirect(expr, mod, ctx) {
  const unwrapped = unwrapExpression(expr);
  if (!unwrapped) {
    return null;
  }
  if (!ts.isJsxSelfClosingElement(unwrapped) && !ts.isJsxElement(unwrapped)) {
    return null;
  }

  const opening = ts.isJsxElement(unwrapped) ? unwrapped.openingElement : unwrapped;
  if (getJsxTagName(opening.tagName) !== "Navigate") {
    return null;
  }

  const target = getJsxAttributeValue(opening.attributes, "to", mod, ctx);
  return typeof target === "string" ? target : "";
}

function getCalleeName(expr) {
  if (ts.isIdentifier(expr)) {
    return expr.text;
  }
  if (ts.isPropertyAccessExpression(expr)) {
    return expr.name.text;
  }
  return "";
}

function findRedirectCallInBody(node, mod, ctx) {
  if (!node) {
    return null;
  }

  const unwrapped = unwrapExpression(node);
  if (ts.isCallExpression(unwrapped)) {
    const calleeName = getCalleeName(unwrapped.expression);
    if (REDIRECT_CALL_NAMES.has(calleeName) && unwrapped.arguments.length > 0) {
      const target = evalStringValue(unwrapped.arguments[0], mod, ctx);
      return target ?? "";
    }
  }

  if (ts.isReturnStatement(unwrapped) && unwrapped.expression) {
    return findRedirectCallInBody(unwrapped.expression, mod, ctx);
  }

  if (ts.isBlock(unwrapped)) {
    for (const stmt of unwrapped.statements) {
      const found = findRedirectCallInBody(stmt, mod, ctx);
      if (found !== null) {
        return found;
      }
    }
  }

  return null;
}

function extractLoaderRedirect(expr, mod, ctx) {
  const unwrapped = unwrapExpression(expr);
  if (!unwrapped) {
    return null;
  }
  if (ts.isArrowFunction(unwrapped) || ts.isFunctionExpression(unwrapped)) {
    return findRedirectCallInBody(unwrapped.body, mod, ctx);
  }
  return null;
}

function resolveCurrentPath(hasExplicitPath, parentPath, rawPath) {
  if (hasExplicitPath) {
    return joinRoutePath(parentPath, rawPath);
  }
  return normalizeRoutePath(parentPath);
}

function resolveRedirectTarget(rawTarget, currentPath, parentPath) {
  if (!rawTarget) {
    return null;
  }
  if (rawTarget.startsWith("/")) {
    return normalizeRoutePath(rawTarget);
  }
  const anchor = currentPath && currentPath !== "/*" ? currentPath : parentPath;
  return joinRoutePath(anchor, rawTarget);
}

function makeRouteRecord({ routePath, source, isIndex, redirectTarget }) {
  const normalized = normalizeRoutePath(routePath);
  const isWildcard = normalized === "/*" || normalized.endsWith("/*");
  return {
    path: normalized,
    source,
    params: extractRouteParams(normalized),
    isIndex: Boolean(isIndex),
    isRedirect: redirectTarget !== null,
    redirectTo: redirectTarget,
    isWildcard,
  };
}

function emitRouteWithChildren(spec, childRoutes, emitted) {
  const childCoversSamePath = childRoutes.some((child) => child.path === spec.currentPath);
  const shouldEmitSelf =
    spec.isIndex ||
    (spec.hasExplicitPath &&
      !childCoversSamePath &&
      (childRoutes.length === 0 || spec.hasRenderableTarget));

  if (shouldEmitSelf) {
    emitted.push(
      makeRouteRecord({
        routePath: spec.currentPath,
        source: spec.source,
        isIndex: spec.isIndex,
        redirectTarget: spec.redirectTarget,
      }),
    );
  }

  for (const child of childRoutes) {
    emitted.push(child);
  }
}

function collectArrayExpression(expr, parentPath, mod, ctx, emitted) {
  const resolved = resolveExpression(expr, mod, ctx);
  if (resolved.node && ts.isArrayLiteralExpression(resolved.node)) {
    collectFromRouteArray(resolved.node, parentPath, resolved.mod, ctx, emitted);
  }
}

function collectFromRouteArray(arrayNode, parentPath, mod, ctx, emitted) {
  const arrayKey = `${mod.filePath}:${arrayNode.pos}:${parentPath}`;
  if (ctx.activeArrays.has(arrayKey)) {
    ctx.warnings.push(`Circular route spread skipped at ${formatSourceLoc(mod, arrayNode)}`);
    return;
  }

  ctx.activeArrays.add(arrayKey);
  try {
    for (const element of arrayNode.elements) {
      if (ts.isSpreadElement(element)) {
        collectArrayExpression(element.expression, parentPath, mod, ctx, emitted);
        continue;
      }
      const resolved = resolveExpression(element, mod, ctx);
      if (resolved.node && ts.isObjectLiteralExpression(resolved.node)) {
        collectFromRouteObject(resolved.node, parentPath, resolved.mod, ctx, emitted);
      }
    }
  } finally {
    ctx.activeArrays.delete(arrayKey);
  }
}

function collectFromRouteObject(objNode, parentPath, mod, ctx, emitted) {
  const pathExpr = findObjectProperty(objNode, "path");
  const indexExpr = findObjectProperty(objNode, "index");
  const childrenExpr = findObjectProperty(objNode, "children");
  const elementExpr = findObjectProperty(objNode, "element");
  const loaderExpr = findObjectProperty(objNode, "loader");

  const hasExplicitPath = pathExpr !== null;
  const rawPath = pathExpr ? evalStringValue(pathExpr, mod, ctx) : null;
  if (hasExplicitPath && rawPath === null) {
    ctx.warnings.push(`Dynamic non-literal route path at ${formatSourceLoc(mod, pathExpr)}`);
    return;
  }

  const isIndex =
    indexExpr !== null && unwrapExpression(indexExpr).kind === ts.SyntaxKind.TrueKeyword;
  const currentPath = resolveCurrentPath(hasExplicitPath, parentPath, rawPath);

  const navRedirect = elementExpr ? extractNavigateRedirect(elementExpr, mod, ctx) : null;
  const loaderRedirect = loaderExpr ? extractLoaderRedirect(loaderExpr, mod, ctx) : null;
  const rawRedirect = navRedirect ?? loaderRedirect;
  const redirectTarget =
    rawRedirect !== null ? resolveRedirectTarget(rawRedirect, currentPath, parentPath) : null;

  const childRoutes = [];
  if (childrenExpr) {
    collectArrayExpression(childrenExpr, currentPath, mod, ctx, childRoutes);
  }

  const hasRenderableProp = Array.from(RENDERABLE_ROUTE_PROPS).some(
    (propName) => findObjectProperty(objNode, propName) !== null,
  );

  emitRouteWithChildren(
    {
      currentPath,
      source: formatSourceLoc(mod, objNode),
      isIndex,
      hasExplicitPath,
      hasRenderableTarget: hasRenderableProp || redirectTarget !== null,
      redirectTarget,
    },
    childRoutes,
    emitted,
  );
}

function inspectJsxRouteAttributes(opening) {
  let elementExpr = null;
  let hasRenderableAttr = false;

  for (const prop of opening.attributes.properties) {
    if (!ts.isJsxAttribute(prop)) {
      continue;
    }
    if (RENDERABLE_ROUTE_PROPS.has(prop.name.text)) {
      hasRenderableAttr = true;
    }
    if (prop.name.text === "element" && prop.initializer && ts.isJsxExpression(prop.initializer)) {
      elementExpr = prop.initializer.expression ?? null;
    }
  }

  return { elementExpr, hasRenderableAttr };
}

function collectJsxChildren(jsxNode, parentPath, mod, ctx, target) {
  if (!ts.isJsxElement(jsxNode)) {
    return;
  }
  for (const child of jsxNode.children) {
    if (ts.isJsxElement(child) || ts.isJsxSelfClosingElement(child)) {
      collectFromJsxRoute(child, parentPath, mod, ctx, target);
    }
  }
}

function collectFromJsxRoute(jsxNode, parentPath, mod, ctx, emitted) {
  const opening = ts.isJsxElement(jsxNode) ? jsxNode.openingElement : jsxNode;
  if (getJsxTagName(opening.tagName) !== "Route") {
    collectJsxChildren(jsxNode, parentPath, mod, ctx, emitted);
    return;
  }

  const rawPath = getJsxAttributeValue(opening.attributes, "path", mod, ctx);
  const indexVal = getJsxAttributeValue(opening.attributes, "index", mod, ctx);
  const isIndex = indexVal === true;
  const hasExplicitPath = typeof rawPath === "string";
  const currentPath = resolveCurrentPath(hasExplicitPath, parentPath, rawPath);

  const { elementExpr, hasRenderableAttr } = inspectJsxRouteAttributes(opening);
  const rawRedirect = elementExpr ? extractNavigateRedirect(elementExpr, mod, ctx) : null;
  const redirectTarget =
    rawRedirect !== null ? resolveRedirectTarget(rawRedirect, currentPath, parentPath) : null;

  const childRoutes = [];
  collectJsxChildren(jsxNode, currentPath, mod, ctx, childRoutes);

  emitRouteWithChildren(
    {
      currentPath,
      source: formatSourceLoc(mod, jsxNode),
      isIndex,
      hasExplicitPath,
      hasRenderableTarget: hasRenderableAttr || redirectTarget !== null,
      redirectTarget,
    },
    childRoutes,
    emitted,
  );
}

function extractRouterBasename(callNode, mod, ctx) {
  if (callNode.arguments.length < 2) {
    return "/";
  }
  const opts = resolveExpression(callNode.arguments[1], mod, ctx);
  if (!opts.node || !ts.isObjectLiteralExpression(opts.node)) {
    return "/";
  }
  const basenameExpr = findObjectProperty(opts.node, "basename");
  const baseVal = basenameExpr ? evalStringValue(basenameExpr, opts.mod, ctx) : null;
  return baseVal ? normalizeRoutePath(baseVal) : "/";
}

function extractRoutesFromCall(callNode, mod, ctx, emitted) {
  const basePath = extractRouterBasename(callNode, mod, ctx);
  const resolved = resolveExpression(callNode.arguments[0], mod, ctx);
  if (!resolved.node) {
    return;
  }

  if (ts.isArrayLiteralExpression(resolved.node)) {
    collectFromRouteArray(resolved.node, basePath, resolved.mod, ctx, emitted);
    return;
  }

  const isFromElements =
    ts.isCallExpression(resolved.node) &&
    getCalleeName(resolved.node.expression) === "createRoutesFromElements" &&
    resolved.node.arguments.length > 0;

  if (isFromElements) {
    const jsxArg = unwrapExpression(resolved.node.arguments[0]);
    if (ts.isJsxElement(jsxArg) || ts.isJsxSelfClosingElement(jsxArg)) {
      collectFromJsxRoute(jsxArg, basePath, resolved.mod, ctx, emitted);
    }
  }
}

function inspectFileForRouters(mod, ctx, emitted) {
  function visit(node) {
    if (ts.isCallExpression(node)) {
      const callee = getCalleeName(node.expression);
      if (ROUTER_CALL_NAMES.has(callee) && node.arguments.length > 0) {
        extractRoutesFromCall(node, mod, ctx, emitted);
        return;
      }
    }

    if (ts.isJsxElement(node) && getJsxTagName(node.openingElement.tagName) === "Routes") {
      collectJsxChildren(node, "/", mod, ctx, emitted);
      return;
    }

    ts.forEachChild(node, visit);
  }

  visit(mod.sourceFile);
}

function deduplicateRoutes(rawRoutes) {
  const deduped = [];
  const indexByPath = new Map();

  for (const route of rawRoutes) {
    const existingIdx = indexByPath.get(route.path);
    if (existingIdx === undefined) {
      indexByPath.set(route.path, deduped.length);
      deduped.push(route);
      continue;
    }
    if (!deduped[existingIdx].isIndex && route.isIndex) {
      deduped[existingIdx] = route;
    }
  }

  return deduped;
}

export function collectRoutes(root) {
  if (!root || typeof root !== "string" || !fs.existsSync(root)) {
    throw new Error(`Invalid route collection root: ${String(root)}`);
  }

  const rootRealPath = fs.realpathSync(root);
  const files = walkSourceFiles(rootRealPath);
  const ctx = {
    rootRealPath,
    moduleCache: new Map(),
    visiting: new Set(),
    activeArrays: new Set(),
    warnings: [],
  };

  const emitted = [];
  for (const filePath of files) {
    const text = fs.readFileSync(filePath, "utf8");
    if (!fileMayContainRouter(text)) {
      continue;
    }
    const mod = parseModule(filePath, rootRealPath, ctx.moduleCache);
    inspectFileForRouters(mod, ctx, emitted);
  }

  return {
    routes: deduplicateRoutes(emitted),
    warnings: [...new Set(ctx.warnings)],
  };
}
