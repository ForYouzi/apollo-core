#!/usr/bin/env python3
"""Checks wiki/: every page in both languages with the same outline and code, links that lead somewhere in
the reader's language, and a navigation that lists every page once.

    python3 scripts/check-wiki.py [--check|--write]     --write makes _Sidebar.md
"""
import pathlib, re, sys

ZH = "-zh-CN"
ORDER = ["Home", "Install", "Usage", "Commands", "Machines", "Templates", "Security", "API", "Development"]
root = pathlib.Path(sys.argv[2] if len(sys.argv) > 2 else pathlib.Path(__file__).resolve().parent.parent) / "wiki"
pages = {p.stem: p.read_text(encoding="utf-8") for p in root.glob("*.md") if p.stem != "_Sidebar"}
errors = []


def split(text):
    """A page's prose lines, and its code blocks."""
    prose, blocks, block = [], [], None
    for line in text.splitlines():
        if line.startswith("```"):
            if block is None:
                block = [line]
            else:
                blocks.append(block)
                block = None
        elif block is None:
            prose.append(line)
        else:
            block.append(line)
    return prose, blocks, block is not None


def headings(prose):
    return [(len(m[1]), m[2].strip()) for line in prose if (m := re.match(r"(#+) (.+)", line))]


def anchors(prose):
    seen, ids = {}, set()
    for _, text in headings(prose):
        slug = re.sub(r"[^\w\- ]", "", text.replace("`", "").lower()).replace(" ", "-")
        n = seen.get(slug, 0)
        seen[slug] = n + 1
        ids.add(f"{slug}-{n}" if n else slug)
    return ids


parts = {name: split(text) for name, text in pages.items()}
for name, (prose, blocks, unclosed) in sorted(parts.items()):
    def bad(why):
        errors.append(f"wiki/{name}.md: {why}")

    chinese = name.endswith(ZH)
    other = name.removesuffix(ZH) if chinese else name + ZH
    if re.search(r"^(<{7}|>{7}) ", pages[name], re.M):
        bad("a merge conflict is left")
    if unclosed:
        bad("a code block is not closed")
    if name.removesuffix(ZH) not in ORDER:
        bad("add the page to ORDER in scripts/check-wiki.py")
    if other not in pages:
        bad(f"{other}.md is missing")
        continue
    if prose[2:3] != [f"[English]({other})" if chinese else f"[简体中文]({other})"]:
        bad(f"line 3 must link to {other}")
    if chinese:
        theirs, their_blocks, _ = parts[other]
        if [d for d, _ in headings(prose)] != [d for d, _ in headings(theirs)]:
            bad(f"its headings differ from {other}.md")
        # A diagram's labels are translated; everything else in a block is the same.
        same = lambda all: [b if not b[0].startswith("```mermaid") else [re.sub(r'"[^"]*"', '""', l) for l in b] for b in all]
        if same(blocks) != same(their_blocks):
            bad(f"its code blocks differ from {other}.md")
        code = lambda lines: sorted(re.findall(r"`([^`]+)`", "\n".join(lines)))
        if missing := set(code(theirs)) ^ set(code(prose)):
            bad(f"inline code differs from {other}.md: {', '.join(sorted(missing)[:6])}")
    for n, line in enumerate(prose):
        for target in re.findall(r"\]\(([^)]+)\)", re.sub(r"`[^`]*`", "", line)):
            if re.match(r"https?://", target):
                continue
            page, _, anchor = target.partition("#")
            page = page or name
            if page not in pages:
                bad(f"no page {page}")
            elif page.endswith(ZH) != chinese and not (n == 2 and page == other):
                bad(f"{page} is in the other language")
            elif anchor and anchor not in anchors(parts[page][0]):
                bad(f"no heading #{anchor} in {page}")


def listing(suffix):
    title = lambda name: next((t for d, t in headings(parts[name][0]) if d == 1), name)
    return "".join(f"- [{title(p + suffix)}]({p + suffix})\n" for p in ORDER if p + suffix in pages)


sidebar = f"**English**\n\n{listing('')}\n<details>\n<summary><b>简体中文</b></summary>\n\n{listing(ZH)}\n</details>\n"
if "--write" in sys.argv[1:2]:
    (root / "_Sidebar.md").write_text(sidebar, encoding="utf-8")
elif not (root / "_Sidebar.md").is_file() or (root / "_Sidebar.md").read_text(encoding="utf-8") != sidebar:
    errors.append("wiki/_Sidebar.md is stale; run just docs")
print("\n".join(errors) or f"wiki: {len(pages)} pages are fine")
sys.exit(bool(errors))
