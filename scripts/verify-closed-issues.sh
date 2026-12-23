#!/usr/bin/env bash
# Issue #1429: regenerate docs/verification-matrix.md.
#
# For every closed contract-repo issue from #1159 onward, find the code and
# tests that reference it, run every workspace test target, and print a
# markdown matrix: issue -> claimed artifacts -> exists -> compiles -> passes
# -> status. A second section checks the test evidence cited by the audit docs.
#
# Usage (from a clean checkout, with `gh` authenticated):
#   bash scripts/verify-closed-issues.sh > /tmp/matrix.md
#   diff /tmp/matrix.md docs/verification-matrix.md
#
# Environment:
#   REPO          GitHub repo to read issues from
#                 (default Invoice-Liquidity-Network/ILN-Smart-Contract)
#   MIN_ISSUE     lowest issue number considered (default 1159)
#   ISSUES_JSON   use this `gh issue list --json number,title,stateReason`
#                 dump instead of calling gh (offline regeneration)
#   TEST_LOG_DIR  reuse per-target `cargo test` logs from a previous run
#                 instead of running the tests (logs are written here too)
#   FOLLOWUPS     TSV of `issue<TAB>follow-up` links
#                 (default scripts/verify-closed-issues.followups.tsv)
#
# Progress goes to stderr; only the matrix goes to stdout.

set -euo pipefail

ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"

REPO="${REPO:-Invoice-Liquidity-Network/ILN-Smart-Contract}"
MIN_ISSUE="${MIN_ISSUE:-1159}"
FOLLOWUPS="${FOLLOWUPS:-scripts/verify-closed-issues.followups.tsv}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
LOGS="${TEST_LOG_DIR:-$WORK/logs}"
mkdir -p "$LOGS"

log() { printf '%s\n' "$*" >&2; }

# ── 1. Closed issues ────────────────────────────────────────────────────────
if [[ -n "${ISSUES_JSON:-}" ]]; then
  cp "$ISSUES_JSON" "$WORK/issues.json"
else
  log "fetching closed issues from $REPO"
  gh issue list -R "$REPO" --state closed --limit 2000 \
    --json number,title,stateReason >"$WORK/issues.json"
fi

# ── 2. Test targets ─────────────────────────────────────────────────────────
cargo metadata --no-deps --format-version 1 >"$WORK/metadata.json"

python3 - "$WORK/metadata.json" "$ROOT" >"$WORK/targets.tsv" <<'PY'
import json, os, sys
meta = json.load(open(sys.argv[1]))
root = sys.argv[2]
for pkg in sorted(meta["packages"], key=lambda p: p["name"]):
    for t in sorted(pkg["targets"], key=lambda t: (t["kind"][0] != "lib", t["name"])):
        kind = t["kind"][0]
        if kind not in ("lib", "test"):
            continue
        src = os.path.relpath(os.path.normpath(t["src_path"]), root)
        print(f'{pkg["name"]}\t{kind}\t{t["name"]}\t{src}')
PY

# Each target runs on its own so a compile error in one target cannot hide the
# results of the others.
while IFS=$'\t' read -r pkg kind name _src; do
  out="$LOGS/$pkg.$kind.$name.log"
  if [[ -n "${TEST_LOG_DIR:-}" && -s "$out" ]]; then
    continue
  fi
  log "cargo test -p $pkg ($kind $name)"
  if [[ "$kind" == lib ]]; then
    cargo test -p "$pkg" --lib --no-fail-fast >"$out" 2>&1 || true
  else
    cargo test -p "$pkg" --test "$name" --no-fail-fast >"$out" 2>&1 || true
  fi
done <"$WORK/targets.tsv"

# ── 3. Matrix ───────────────────────────────────────────────────────────────
CONTRACTS_COMMIT="$(git log -1 --format=%h -- contracts)"

python3 - "$WORK" "$LOGS" "$MIN_ISSUE" "$CONTRACTS_COMMIT" "$FOLLOWUPS" <<'PY'
import glob, json, os, re, sys

work, logs, min_issue, commit, followups_path = sys.argv[1:6]
min_issue = int(min_issue)

# ── selection ───────────────────────────────────────────────────────────────
# Out of scope (#1429): indexer/SDK issues; also CLI, notifications, frontend,
# deployment scripts, CI/build tooling and private security-channel requests,
# none of which live in the contract crates.
EXCLUDE = re.compile(
    r"indexer|\bsdk\b|\bcli\b|notification|webhook|frontend|"
    r"deploy script|deployment (rollback|signer|summary)|"
    r"\(deployment\)(?!.*(constructor|initiali))|"
    r"security report|private (security )?channel|\(ci\)|\(build\)|\(e2e\)|"
    r"test e2e|release[- ]gate|release manifest",
    re.I,
)

issues = []
for it in json.load(open(os.path.join(work, "issues.json"))):
    n, title = it["number"], it["title"].strip()
    if n < min_issue or (it.get("stateReason") or "COMPLETED") != "COMPLETED":
        continue
    if EXCLUDE.search(title):
        continue
    issues.append((n, title))
issues.sort()

# ── test results ────────────────────────────────────────────────────────────
targets = []  # (pkg, kind, name, src)
for line in open(os.path.join(work, "targets.tsv")):
    targets.append(tuple(line.rstrip("\n").split("\t")))

RESULT = re.compile(r"^test (\S+)(?: - should panic)? \.\.\. (ok|FAILED|ignored)", re.M)
results = {}   # (pkg, target) -> {test_path: status}
compiled = {}  # (pkg, target) -> bool
for pkg, kind, name, _src in targets:
    text = open(os.path.join(logs, f"{pkg}.{kind}.{name}.log"), errors="replace").read()
    key = (pkg, name)
    compiled[key] = "could not compile" not in text and "error[E" not in text
    results[key] = {m.group(1): m.group(2) for m in RESULT.finditer(text)}

# ── source inventory ────────────────────────────────────────────────────────
crate_dirs = {}
for pkg, kind, name, src in targets:
    if kind == "lib":
        crate_dirs[pkg] = os.path.dirname(os.path.dirname(src))  # contracts/<crate>
target_by_src = {src: (pkg, name) for pkg, kind, name, src in targets}

rs_files = sorted(
    f for f in glob.glob("contracts/**/*.rs", recursive=True)
    if "/target/" not in f and "/examples/" not in f
)
text_of = {f: open(f, errors="replace").read() for f in rs_files}

ISSUE_REF = re.compile(r"#(\d{3,5})(?:\s*[–-]\s*#?(\d{3,5}))?")

def refs(text):
    out = set()
    for m in ISSUE_REF.finditer(text):
        a = int(m.group(1))
        b = int(m.group(2)) if m.group(2) else a
        out.update(range(a, b + 1) if 0 <= b - a <= 20 else (a,))
    return out

def crate_of(path):
    for pkg, d in crate_dirs.items():
        if path.startswith(d + "/"):
            return pkg
    return None

# `mod x;` declarations (with the comment block above them) and `#[path]` mods.
MOD_DECL = re.compile(
    r"((?:^[ \t]*//[^\n]*\n|^[ \t]*#\[[^\n]*\]\n)*)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;",
    re.M,
)
PATH_MOD = re.compile(r'#\[path\s*=\s*"([^"]+)"\]\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)')
declared = {}   # (pkg, module name) -> refs from the comment above the decl
path_mods = {}  # file -> (pkg, module name)
for f, t in text_of.items():
    pkg = crate_of(f)
    for m in MOD_DECL.finditer(t):
        if pkg:
            declared.setdefault((pkg, m.group(2)), set()).update(refs(m.group(1)))
    for m in PATH_MOD.finditer(t):
        tgt = os.path.normpath(os.path.join(os.path.dirname(f), m.group(1)))
        path_mods[tgt] = (crate_of(f), m.group(2))

def owner(f):
    """(pkg, target, module name or None) that compiles `f`, or None."""
    if f in target_by_src:
        pkg, name = target_by_src[f]
        return pkg, name, None
    if f in path_mods:
        pkg, mod = path_mods[f]
        return pkg, pkg, mod
    pkg = crate_of(f)
    if not pkg:
        return None
    stem = os.path.splitext(os.path.basename(f))[0]
    if stem == "mod":
        stem = os.path.basename(os.path.dirname(f))
    in_tests_dir = f.startswith(crate_dirs[pkg] + "/tests/")
    if (pkg, stem) in declared:
        if in_tests_dir:
            # a helper module of an integration test target
            return None
        return pkg, pkg, stem
    return None

TEST_FN = re.compile(r"#\[test\][^\n]*\n(?:\s*#\[[^\n]*\]\n)*\s*(?:pub\s+)?(?:async\s+)?fn\s+(\w+)")
HEADER = re.compile(r"\A(?:\s*(?://[^\n]*|#!\[[^\n]*\])\n)*")

tests = []  # dicts: file, name, refs, owner
for f, t in text_of.items():
    matches = list(TEST_FN.finditer(t))
    if not matches:
        continue
    header = refs(HEADER.match(t).group(0))
    stem = os.path.splitext(os.path.basename(f))[0]
    own = owner(f)
    header |= declared.get((own[0], own[2] or stem), set()) if own else set()
    for i, m in enumerate(matches):
        # The comment block above the test and its body (up to the next test).
        start = t.rfind("\n\n", 0, m.start()) + 2
        end = matches[i + 1].start() if i + 1 < len(matches) else len(t)
        tests.append({
            "file": f, "name": m.group(1), "stem": stem, "owner": own,
            "refs": header | refs(t[start:end]),
        })

def outcome(test):
    """ok | FAILED | ignored | not-compiled | not-run"""
    own = test["owner"]
    if own is None:
        return "not-compiled"
    pkg, target, mod = own
    if not compiled.get((pkg, target), False):
        return "not-compiled"
    res = results.get((pkg, target), {})
    want = mod or (test["stem"] if test["file"] not in target_by_src else None)
    hits = [s for p, s in res.items()
            if p.split("::")[-1] == test["name"] and (want is None or want in p.split("::"))]
    if not hits:
        return "not-run"
    return "FAILED" if "FAILED" in hits else ("ok" if "ok" in hits else "ignored")

for t in tests:
    t["outcome"] = outcome(t)

source_refs = {}
for f, t in text_of.items():
    if f.endswith("test.rs") or "/tests" in f or os.path.basename(f).startswith("tests_"):
        continue
    for n in refs(t):
        source_refs.setdefault(n, set()).add(f)

doc_files = sorted(glob.glob("docs/**/*.md", recursive=True))
doc_files = [d for d in doc_files if not d.endswith("verification-matrix.md")
             and not d.endswith("verification-followups.md")]
doc_text = {d: open(d, errors="replace").read() for d in doc_files}
doc_refs = {}
for d, t in doc_text.items():
    for n in refs(t):
        doc_refs.setdefault(n, set()).add(d)

followups = {}
if os.path.exists(followups_path):
    for line in open(followups_path):
        line = line.rstrip("\n")
        if line and not line.startswith("#"):
            key, link = line.split("\t", 1)
            followups[key] = link

# ── rows ────────────────────────────────────────────────────────────────────
def fmt_followup(key):
    link = followups.get(key)
    if not link:
        return "**needs follow-up**"
    return ", ".join(
        f"[{x}](verification-followups.md#{x.lower()})" if re.fullmatch(r"F\d+", x) else x
        for x in (part.strip() for part in link.split(","))
    )

rows, counts = [], {}
for n, title in issues:
    mine = [t for t in tests if n in t["refs"]]
    src = sorted(source_refs.get(n, ()))
    docs = sorted(doc_refs.get(n, ()))
    by = {}
    for t in mine:
        by[t["outcome"]] = by.get(t["outcome"], 0) + 1
    ok, failed = by.get("ok", 0), by.get("FAILED", 0)
    not_compiled, not_run = by.get("not-compiled", 0), by.get("not-run", 0)
    ran = ok + failed

    files = sorted({t["file"].replace("contracts/", "") for t in mine})
    artifact = []
    if mine:
        shown = ", ".join(f"`{f}`" for f in files[:3])
        artifact.append(f"{len(mine)} test(s) in {shown}" + (f" +{len(files) - 3}" if len(files) > 3 else ""))
    if src:
        artifact.append(f"code: {len(src)} file(s)")
    if not artifact:
        artifact.append(f"docs only ({len(docs)} file(s))" if docs else "none found")

    exists = "Yes" if (mine or src) else "No"
    if not mine:
        compiles = "n/a"
    elif not_compiled == 0:
        compiles = "Yes"
    elif not_compiled == len(mine):
        compiles = "No"
    else:
        compiles = f"Partly ({not_compiled} not compiled)"
    passes = f"{ok}/{ran}" if ran else "—"
    if not_run:
        passes += f" ({not_run} not run)"

    notes = []
    if mine and failed == 0 and not_compiled == 0 and ran:
        status = "Verified"
    elif mine and (failed or not_compiled):
        status = "Broken"
        failing = sorted(t["name"] for t in mine if t["outcome"] == "FAILED")
        if failing:
            notes.append("failing: " + ", ".join(f"`{x}`" for x in failing[:4])
                         + (f" +{len(failing) - 4}" if len(failing) > 4 else ""))
        unwired = sorted({t["file"].replace("contracts/", "") for t in mine if t["outcome"] == "not-compiled"})
        if unwired:
            notes.append("not compiled: " + ", ".join(f"`{x}`" for x in unwired[:3])
                         + (f" +{len(unwired) - 3}" if len(unwired) > 3 else ""))
    elif mine:
        status = "Missing"
        notes.append("tests found but none ran")
    elif src:
        status = "Missing"
        notes.append("code references the issue; no test does")
    elif docs:
        status = "Doc-only"
    else:
        status = "Missing"
        notes.append("no code, test or doc references the issue")
    counts[status] = counts.get(status, 0) + 1
    follow = fmt_followup(str(n)) if status in ("Broken", "Missing") else ""
    rows.append(f"| #{n} | {title.replace('|', '/')} | {'; '.join(artifact)} | {exists} | "
                f"{compiles} | {passes} | {status} | {'; '.join(notes)} | {follow} |")

# ── output ──────────────────────────────────────────────────────────────────
P = print
P("# Verification matrix: closed contract issues")
P()
P("<!-- Generated by scripts/verify-closed-issues.sh (Issue #1429). Do not edit by hand; regenerate. -->")
P()
P(f"Contracts tree: `{commit}` (last commit touching `contracts/`). Regenerate with")
P("`bash scripts/verify-closed-issues.sh > docs/verification-matrix.md`.")
P()
P("## Selection rule")
P()
P(f"Every issue in the ILN-Smart-Contract repository that is **closed as completed** with")
P(f"number **≥ #{min_issue}**, except issues whose title names a component outside the")
P("contract crates: indexer, SDK, CLI, notifications/webhooks, frontend, deployment")
P("scripts, CI/build tooling, release gating, and private security-channel requests.")
P()
P("## Method")
P()
P("* **Claimed artifact**: tests and code are linked to an issue by its `#number` in")
P("  comments: the test's own comment block or body, the test file's header, or the")
P("  comment above the `mod` declaration that wires the file in. Work that landed without")
P("  an issue tag is invisible to this method and shows as *Missing*.")
P("* **Compiles**: the test's file is part of a compiled target (declared with `mod`,")
P("  `#[path]`, or a Cargo test target) and that target compiled.")
P("* **Test passes**: `passed/ran`, taken from running every workspace test target")
P("  separately with `cargo test -p <crate> --lib|--test <name> --no-fail-fast`.")
P("* **Status**: *Verified* = at least one linked test ran and all linked tests passed;")
P("  *Broken* = a linked test fails or is not compiled; *Missing* = code but no test, or")
P("  nothing found; *Doc-only* = only documentation references the issue.")
P("* Statuses are facts about this checkout, not judgements about the original work.")
P()
P("## Summary")
P()
P("| Status | Issues |")
P("| --- | --- |")
for s in ("Verified", "Broken", "Missing", "Doc-only"):
    P(f"| {s} | {counts.get(s, 0)} |")
P()
P("## Matrix")
P()
P("| Issue | Title | Claimed artifact | Exists | Compiles | Test passes | Status | Notes | Follow-up |")
P("| --- | --- | --- | --- | --- | --- | --- | --- | --- |")
for r in rows:
    P(r)
P()

P("## Test targets")
P()
P("| Crate | Target | Compiles | Passed | Failed | Ignored |")
P("| --- | --- | --- | --- | --- | --- |")
for pkg, kind, name, _src in targets:
    res = results[(pkg, name)]
    vals = list(res.values())
    P(f"| {pkg} | {'lib' if kind == 'lib' else name} | {'Yes' if compiled[(pkg, name)] else '**No**'} | "
      f"{vals.count('ok')} | {vals.count('FAILED')} | {vals.count('ignored')} |")
P()

failing = sorted({(t['owner'][0], t['file'].replace('contracts/', ''), t['name'])
                  for t in tests if t["outcome"] == "FAILED"})
P("### Failing tests")
P()
if failing:
    for pkg, f, name in failing:
        P(f"* `{pkg}` `{f}`: `{name}`")
else:
    P("None.")
P()

unwired = sorted({t["file"] for t in tests if t["owner"] is None})
P("### Test files that are not compiled")
P()
P("These files contain `#[test]` functions but are not declared as a module or test")
P("target, so their tests never compile or run.")
P()
for f in unwired:
    n = sum(1 for t in tests if t["file"] == f)
    P(f"* `{f.replace('contracts/', '')}` ({n} tests)")
P()

# ── audit-doc evidence ──────────────────────────────────────────────────────
AUDIT_DOCS = [
    "docs/pre-audit-checklist.md",
    "docs/audit-evidence-remediation-map.md",
    "docs/custody-and-payout-matrix.md",
    "docs/invoice-lifecycle-invariants.md",
]
by_name = {}
for t in tests:
    by_name.setdefault(t["name"], []).append(t)
test_files = {}
for t in tests:
    test_files.setdefault(os.path.basename(t["file"]), []).append(t)

def summarize(group):
    oc = [t["outcome"] for t in group]
    ok, bad, nc, nr = oc.count("ok"), oc.count("FAILED"), oc.count("not-compiled"), oc.count("not-run")
    if nc == len(oc):
        return "No", "—", "Not compiled"
    ran = ok + bad
    comp = "Yes" if nc == 0 else f"Partly ({nc} not compiled)"
    res = f"{ok}/{ran}" if ran else "—"
    if nr:
        res += f" ({nr} not run)"
    if bad or nc:
        return comp, res, "Not verified"
    if not ran:
        return comp, res, "Not run"
    return comp, res, "Passes"

TOKEN = re.compile(r"`([A-Za-z0-9_./*:-]+)`")
P("## Test evidence cited in audit documents")
P()
P("Every backticked test name, test-name glob (`prefix_*`) or test file cited in the")
P("audit documents, resolved against this checkout. Only *Passes* rows are evidence.")
for d in AUDIT_DOCS:
    if d not in doc_text:
        continue
    seen, out = set(), []
    for m in TOKEN.finditer(doc_text[d]):
        tok = m.group(1)
        base = tok.split("::")[-1]
        if tok in seen:
            continue
        group, kind = None, None
        if base.endswith(".rs"):
            # Only test files: `lib.rs` and friends are not evidence by name.
            if re.match(r"(tests?_.*|.*_tests?)\.rs$", os.path.basename(base)):
                group = [t for ts in test_files.values() for t in ts
                         if ("/" + t["file"]).endswith("/" + base.lstrip("./"))]
                kind = "file"
        elif base.endswith("*") and re.fullmatch(r"[a-z0-9_]+\*", base):
            group = [t for n, ts in by_name.items() if n.startswith(base[:-1]) for t in ts]
            kind = "glob"
            if not group and not re.match(r"(test|es|prop|c\d+)_", base):
                group = None
        elif base in by_name:
            group, kind = by_name[base], "test"
        elif re.fullmatch(r"(test_|prop_|es_)[a-z0-9_]+", base):
            group, kind = [], "test"
        if group is None:
            continue
        seen.add(tok)
        if not group:
            out.append(f"| `{tok}` | {kind} | **No** | — | — | Not found |")
        else:
            comp, res, verdict = summarize(group)
            v = verdict if verdict == "Passes" else f"**{verdict}**"
            out.append(f"| `{tok}` | {kind} | Yes | {comp} | {res} | {v} |")
    P()
    P(f"### `{d}`")
    P()
    if not out:
        P("No test names cited.")
        continue
    P("| Cited | Kind | Found | Compiles | Passed/ran | Verdict |")
    P("| --- | --- | --- | --- | --- | --- |")
    for line in out:
        P(line)
PY
