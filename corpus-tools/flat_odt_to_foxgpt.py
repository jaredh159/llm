#!/usr/bin/env python3
"""flat_odt_to_foxgpt.py — companion to docx_to_foxgpt.py for sources
that have NO H1 book header (title is H2/plain text) or no headings at
all. Same cleaning pipeline (pandoc JSON AST -> strip Notes/Tables ->
plain render -> brace/footnote/imprint cleanup -> ALLCAPS-header,
one-paragraph-per-line format); the ONLY difference is the segmentation
anchor:

  * --chapter-level L : one file per Header of level L (deeper/other
    headers between them fold into that chapter's title, like the
    original tool merges multi-line headings). Sub-threshold sections
    fold forward (MIN_CHAPTER_CHARS).
  * --single          : the whole work is one file (headerless sources
    e.g. a flat treatise).

It reuses the *exact* validated helpers from docx_to_foxgpt.py, so the
text cleaning is identical to the H1 path. Output filename convention is
identical:  en--<author>--<work>--original--<NNN>--<slug>.txt

USAGE
  python3 flat_odt_to_foxgpt.py --odt F.odt --inspect
  python3 flat_odt_to_foxgpt.py --odt F.odt --author a --work-slug w \
      --title "BOOK TITLE" --out ~/Desktop/foxgpt/intake \
      --skip-leading-blocks N [--chapter-level 2 | --single]
"""
import argparse, sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from docx_to_foxgpt import (  # reuse the validated pipeline verbatim
    docx_to_ast, render, slug, is_front_noise, htext, itext,
    MIN_CHAPTER_CHARS, CHAPTER_PAT,
)
import re


def inspect(B):
    from collections import Counter
    print("top-level blocks:", len(B), dict(Counter(b["t"] for b in B)))
    lv = Counter(b["c"][0] for b in B if b["t"] == "Header")
    print("header levels:", dict(lv) or "NONE")
    for idx, b in enumerate(B):
        if b["t"] == "Header":
            print(f"[{idx:4d}] H{b['c'][0]}  {htext(b)[:70]!r}")


def sections_at_level(B, level):
    """[(title|None, [blocks]), ...] splitting on Header == level.
    Consecutive headers (any level) after a split header merge into its
    title, mirroring docx_to_foxgpt.segment()'s multi-line-heading rule.
    Tables dropped. Leading pre-title blocks become an untitled lead."""
    out, cur_title, cur_blocks = [], None, []
    i, n = 0, len(B)
    while i < n:
        b = B[i]
        if b["t"] == "Table":
            i += 1
            continue
        if b["t"] == "Header" and b["c"][0] == level:
            if cur_title is not None or cur_blocks:
                out.append((cur_title, cur_blocks))
            parts = [htext(b)]
            i += 1
            while i < n and B[i]["t"] == "Header" and B[i]["c"][0] != level:
                parts.append(htext(B[i]))
                i += 1
            cur_title, cur_blocks = " — ".join(p for p in parts if p), []
            continue
        cur_blocks.append(b)
        i += 1
    if cur_title is not None or cur_blocks:
        out.append((cur_title, cur_blocks))
    return [s for s in out if s[0] is not None or s[1]]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--odt", required=True)
    ap.add_argument("--out")
    ap.add_argument("--author")
    ap.add_argument("--work-slug")
    ap.add_argument("--title", help="ALLCAPS header for --single / book")
    ap.add_argument("--skip-leading-blocks", type=int, default=0)
    ap.add_argument("--chapter-level", type=int,
                    help="split into one file per Header of this level")
    ap.add_argument("--single", action="store_true",
                    help="emit the whole work as one file")
    ap.add_argument("--inspect", action="store_true")
    a = ap.parse_args()

    doc = docx_to_ast(a.odt)
    api, B = doc["pandoc-api-version"], doc["blocks"]
    if a.inspect:
        inspect(B)
        return
    if not (a.out and a.author and a.work_slug):
        sys.exit("--out, --author, --work-slug required unless --inspect")

    B = B[a.skip_leading_blocks:]
    book_title = (a.title or a.work_slug.replace("-", " ")).strip()

    if a.single or not a.chapter_level:
        secs = [(None, [b for b in B if b["t"] != "Table"])]
    else:
        secs = sections_at_level(B, a.chapter_level)
        if not secs:
            secs = [(None, [b for b in B if b["t"] != "Table"])]

    # front-noise strip per section (imprints / title-page echoes)
    cleaned = []
    for title, blocks in secs:
        kept, front = [], True
        for b in blocks:
            if front and is_front_noise(b, book_title):
                continue
            if b["t"] == "Para" and len(itext(b["c"]).strip()) >= 120:
                front = False
            kept.append(b)
        cleaned.append((title, kept))

    # fold sub-threshold sections forward (no near-empty files)
    folded, carry_t, carry_b = [], None, []
    for t, blk in cleaned:
        if len(render(blk, api)) < MIN_CHAPTER_CHARS:
            carry_b += blk
            if carry_t is None:
                carry_t = t
            continue
        folded.append((carry_t or t, carry_b + blk))
        carry_t, carry_b = None, []
    if carry_b:
        if folded:
            folded[-1] = (folded[-1][0], folded[-1][1] + carry_b)
        else:
            folded.append((carry_t or book_title, carry_b))

    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    single = len(folded) == 1
    total, manifest = 0, []
    for ci, (ctitle, cblocks) in enumerate(folded, 1):
        body = render(cblocks, api)
        if not body:
            continue
        header = (book_title if (single or not ctitle) else ctitle).strip()
        header = re.sub(r"\s+([,.;:!?])", r"\1", re.sub(r"\s{2,}", " ", header))
        if single:
            cslug = a.work_slug
        else:
            cslug = slug(ctitle or header)
            bts = slug(book_title)
            if bts and cslug.startswith(bts + "-"):
                cslug = cslug[len(bts) + 1:]
            cslug = re.sub(r"\b(.+?)-\1\b", r"\1", cslug).strip("-")[:55] \
                .strip("-") or a.work_slug
        text = header.upper() + "\n\n" + body + "\n"
        fn = f"en--{a.author}--{a.work_slug}--original--{ci:03d}--{cslug}.txt"
        (out / fn).write_text(text, encoding="utf-8")
        n = len(text.encode())
        total += n
        manifest.append((fn, n))

    print(f"files={len(manifest)} bytes={total:,} "
          f"(~{total/4500:.0f}k tokens @4.5 B/tok)")
    for fn, sz in manifest:
        print(f"  {sz:8,}  {fn}")


if __name__ == "__main__":
    main()
