#!/usr/bin/env python3
"""
docx_to_foxgpt.py — convert a .docx of archaic-English works into
foxgpt-style per-chapter plain-text files.

Pipeline: docx --pandoc--> JSON AST --> segment by canonical heading
levels --> render each chapter back through pandoc's plain writer.
Working from the AST (not markdown/gfm, which mangle headings) is what
makes footnote and table removal exact.

What it does, structurally:
  * runs `pandoc <docx> -t json` internally (needs pandoc on PATH)
  * drops every Table block (cover-page TOCs are tables)
  * drops every Note inline (footnotes / scholarly apparatus)
  * merges multi-line / consecutive headings into one title
  * splits H1 = book, deeper headings = chapters
  * filters publisher imprints + title-page fragments from the
    front of each section (salutations like "My Dear Friend," survive)
  * removes inline {scripture}/{page}/{cite} brace spans
  * folds sub-threshold fragments forward (no near-empty files)
  * one paragraph per line, blank-line separated, ALLCAPS title header
  * names files  en--<author>--<work>--original--<NNN>--<slug>.txt

USAGE
  # 1. recon — look at the structure before converting:
  python3 docx_to_foxgpt.py --docx BOOK.docx --inspect

  # 2. convert (pick a work-slug list from the inspect output, or omit
  #    --work-slugs to auto-slug book titles; set --skip-leading-blocks
  #    to the number of cover/TOC blocks inspect shows before book 1):
  python3 docx_to_foxgpt.py --docx BOOK.docx \
      --author william-law --out ~/Desktop/foxgpt/law \
      --work-slugs demonstration-of-errors,grounds-of-regeneration,... \
      --skip-leading-blocks 3

PER-SOURCE TUNING (every new docx is a little different — see README):
  --skip-leading-blocks  N cover/TOC blocks to drop (read from --inspect)
  --work-slugs           ordered tidy slugs, one per H1 book; mismatch ->
                         auto-slug from titles (warns, never crashes)
  IMPRINT_PATS / CHAPTER_PAT below are tuned for 17th–19th-c. devotional
  English (London printers, "Chapter/Letter/Dialogue/Part"). Widen them
  if a new source uses different section words or imprints.

ALWAYS run the QC block in the README after converting.
"""
import argparse, json, re, subprocess, sys, tempfile, unicodedata
from pathlib import Path

MIN_CHAPTER_CHARS = 800  # below this, a section folds forward

# --- register-specific heuristics (tunable per source) ---------------
CHAPTER_PAT = re.compile(
    r"^\s*(chapter|letter|the\s+\w+\s+dialogue|part\s+[ivxlc]+\.?\s*chapter|"
    r"\bspirit\s+of\s+(prayer|love)\b.*\bdialogue|part\s+the\s+\w+\b)",
    re.I,
)
IMPRINT_PATS = [
    re.compile(r"^\s*by\s*$", re.I),
    re.compile(r"^\s*(by\s+)?(the\s+rev[^\s]*\s+)?(mr\.?\s+)?w(illia)?m\.?\s*law\b", re.I),
    re.compile(r"\bm\.?\s*a\.?\.?\s*$", re.I),
    re.compile(r"^\s*lond(on|\.)", re.I),
    re.compile(r"^\s*printed\s+(for|by)\b", re.I),
    re.compile(r"pater-?noster", re.I),
    re.compile(r"^\s*no\.?\s*\d{1,4}\b.*\d{4}\.?\s*$", re.I),  # address + year
    re.compile(r"^\s*\d{3,4}\.?\s*$"),                          # bare year
    re.compile(r"^\s*the\s+\w+\s+edition\b", re.I),
    re.compile(r"^\s*revised\s+and\s+corrected\b", re.I),
    re.compile(r"^\s*part\s+[ivxlc]+\.?\s*$", re.I),
    re.compile(r"^\s*the\s*$", re.I),                           # split title line
    re.compile(r"^\s*(the\s+)?(first|second|third|fourth|fifth)\s+dialogue\.?\s*$", re.I),
    re.compile(r"^\s*—?\s*[a-z]\.\s*[a-z]\.(\s+[a-z]\.\s*[a-z]\.)?\s*$", re.I),
]
# ---------------------------------------------------------------------


def _norm(s):
    return re.sub(r"[^a-z0-9]+", "", s.lower())


def strip_notes(x):
    """Recursively drop Note inlines (footnotes / scholarly apparatus)."""
    if isinstance(x, list):
        return [strip_notes(v) for v in x
                if not (isinstance(v, dict) and v.get("t") == "Note")]
    if isinstance(x, dict):
        return {k: strip_notes(v) for k, v in x.items()}
    return x


def itext(ils):
    o = []
    for i in ils:
        t = i["t"]
        if t == "Str":
            o.append(i["c"])
        elif t in ("Space", "SoftBreak", "LineBreak"):
            o.append(" ")
        elif t in ("Emph", "Strong", "Underline", "SmallCaps", "Strikeout",
                   "Superscript", "Subscript"):
            o.append(itext(i["c"]))
        elif t == "Span":
            o.append(itext(i["c"][1]))
        elif t == "Quoted":
            q = "“”" if i["c"][0]["t"] == "DoubleQuote" else "‘’"
            o.append(q[0] + itext(i["c"][1]) + q[1])
        elif t == "Link":
            o.append(itext(i["c"][1]))
        elif t == "Note":
            pass
    return "".join(o)


def htext(blk):
    return itext(blk["c"][2]).strip()


def is_front_noise(blk, book_title):
    """Title-page fragments: imprints, addresses, running-title echoes.
    Salutations ('My Dear Friend,') match nothing here and survive."""
    if blk["t"] != "Para":
        return False
    txt = itext(blk["c"]).strip()
    if len(txt) > 90:
        return False
    if any(p.search(txt) for p in IMPRINT_PATS):
        return True
    nt, nb = _norm(txt), _norm(book_title)
    return len(nt) >= 6 and (nt in nb or nb in nt)


def slug(s):
    s = unicodedata.normalize("NFKD", s).encode("ascii", "ignore").decode()
    s = re.sub(r"[^a-z0-9]+", "-", s.lower()).strip("-")
    return re.sub(r"-{2,}", "-", s)[:70] or "untitled"


def render(blocks, api):
    if not blocks:
        return ""
    sub = {"pandoc-api-version": api, "meta": {}, "blocks": strip_notes(blocks)}
    r = subprocess.run(["pandoc", "-f", "json", "-t", "plain", "--wrap=none"],
                        input=json.dumps(sub), capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError(r.stderr)
    t = r.stdout
    t = re.sub(r"\s*\{[^{}\n]*\}\s*", " ", t)    # drop {scripture/page} spans
    t = re.sub(r"[ \t]+([,.;:!?])", r"\1", t)     # heal space-before-punct
    t = re.sub(r"[ \t]{2,}", " ", t)
    t = "\n".join(ln.strip() for ln in t.split("\n"))
    return re.sub(r"\n{3,}", "\n\n", t).strip()


def docx_to_ast(docx):
    with tempfile.NamedTemporaryFile(suffix=".json", delete=False) as f:
        tmp = f.name
    r = subprocess.run(["pandoc", str(docx), "-t", "json", "-o", tmp],
                        capture_output=True, text=True)
    if r.returncode != 0:
        sys.exit(f"pandoc failed: {r.stderr}")
    doc = json.load(open(tmp))
    Path(tmp).unlink(missing_ok=True)
    return doc


def inspect(B):
    from collections import Counter
    print("top-level blocks:", len(B), dict(Counter(b["t"] for b in B)))
    print("\nidx   lvl  heading   (first body line after it)")
    for idx, b in enumerate(B):
        if b["t"] == "Header":
            nxt = ""
            for j in range(idx + 1, min(idx + 6, len(B))):
                if B[j]["t"] == "Para":
                    nxt = itext(B[j]["c"]).strip()[:70]
                    break
                if B[j]["t"] == "Header":
                    break
            print(f"[{idx:4d}] H{b['c'][0]}  {htext(b)[:60]!r:62}  {nxt!r}")
    print("\n-> set --skip-leading-blocks to the index of the first real "
          "book H1; pass --work-slugs as one slug per H1 book in order.")


def segment(B):
    """B -> [(book_title, [(chapter_title|None, [blocks]), ...]), ...]"""
    books, i, n = [], 0, len(B)
    while i < n:
        if not (B[i]["t"] == "Header" and B[i]["c"][0] == 1):
            i += 1
            continue
        title_parts = [htext(B[i])]
        i += 1
        while i < n and B[i]["t"] == "Header" and not CHAPTER_PAT.match(htext(B[i])):
            title_parts.append(htext(B[i]))
            i += 1
        book_title = " — ".join(t for t in title_parts if t)
        chapters, cur_title, cur_blocks, front = [], None, [], True
        while i < n:
            b = B[i]
            if b["t"] == "Table":
                i += 1
                continue
            if b["t"] == "Header" and b["c"][0] == 1:
                break
            if b["t"] == "Header":
                if cur_title is not None or cur_blocks:
                    chapters.append((cur_title, cur_blocks))
                parts = [htext(b)]
                i += 1
                while i < n and B[i]["t"] == "Header" and B[i]["c"][0] != 1:
                    parts.append(htext(B[i]))
                    i += 1
                cur_title, cur_blocks, front = " — ".join(p for p in parts if p), [], True
                continue
            if front and is_front_noise(b, book_title):
                i += 1
                continue
            if b["t"] == "Para" and len(itext(b["c"]).strip()) >= 120:
                front = False
            cur_blocks.append(b)
            i += 1
        if cur_title is not None or cur_blocks:
            chapters.append((cur_title, cur_blocks))
        chapters = [c for c in chapters if c[0] is not None or c[1]]
        books.append((book_title, chapters))
    return books


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--docx", required=True)
    ap.add_argument("--out")
    ap.add_argument("--author", help="author slug, e.g. william-law")
    ap.add_argument("--work-slugs", default="",
                    help="comma-separated tidy slugs, one per H1 book")
    ap.add_argument("--skip-leading-blocks", type=int, default=0,
                    help="cover/TOC blocks to drop (see --inspect)")
    ap.add_argument("--inspect", action="store_true",
                    help="print the AST structure map and exit")
    a = ap.parse_args()

    doc = docx_to_ast(a.docx)
    api, B = doc["pandoc-api-version"], doc["blocks"]

    if a.inspect:
        inspect(B)
        return
    if not (a.out and a.author):
        sys.exit("--out and --author are required unless --inspect")

    B = B[a.skip_leading_blocks:]
    books = segment(B)

    wanted = [s for s in a.work_slugs.split(",") if s]
    if wanted and len(wanted) != len(books):
        print(f"WARN: --work-slugs has {len(wanted)} entries but {len(books)} "
              f"books detected; auto-slugging from titles instead.",
              file=sys.stderr)
        wanted = []
    work_slugs = wanted or [slug(bt) for bt, _ in books]

    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    total, manifest = 0, []
    for bi, (book_title, chapters) in enumerate(books):
        work = work_slugs[bi]
        folded, carry_title, carry_blocks = [], None, []
        for ct, cb in chapters:
            if len(render(cb, api)) < MIN_CHAPTER_CHARS:  # fold forward
                carry_blocks += cb
                if carry_title is None:
                    carry_title = ct
                continue
            folded.append((carry_title or ct, carry_blocks + cb))
            carry_title, carry_blocks = None, []
        if carry_blocks:
            if folded:
                folded[-1] = (folded[-1][0], folded[-1][1] + carry_blocks)
            else:
                folded.append((carry_title or book_title, carry_blocks))
        if not folded:
            folded = [(book_title, [b for _, cb in chapters for b in cb])]

        single = len(folded) == 1
        bt_slug = slug(book_title)
        for ci, (ctitle, cblocks) in enumerate(folded, 1):
            header = (book_title if (single or not ctitle) else ctitle).strip()
            header = re.sub(r"\s+([,.;:!?])", r"\1", re.sub(r"\s{2,}", " ", header))
            body = render(cblocks, api)
            if not body:
                continue
            if single:
                cslug = work
            else:
                cslug = slug(ctitle or header)
                if bt_slug and cslug.startswith(bt_slug + "-"):
                    cslug = cslug[len(bt_slug) + 1:]
                cslug = re.sub(r"\b(.+?)-\1\b", r"\1", cslug).strip("-")[:55].strip("-") or work
            text = header.upper() + "\n\n" + body + "\n"
            fn = f"en--{a.author}--{work}--original--{ci:03d}--{cslug}.txt"
            (out / fn).write_text(text, encoding="utf-8")
            total += len(text.encode("utf-8"))
            manifest.append((fn, len(text.encode("utf-8"))))

    print(f"books={len(books)} files={len(manifest)} bytes={total:,} "
          f"(~{total/4500:.0f}k tokens @4.5 B/tok)")
    for fn, sz in manifest:
        print(f"  {sz:8,}  {fn}")


if __name__ == "__main__":
    main()
