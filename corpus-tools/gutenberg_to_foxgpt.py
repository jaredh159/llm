#!/usr/bin/env python3
"""
gutenberg_to_foxgpt.py — convert a Project Gutenberg plain-text ebook
into foxgpt-style per-chapter files (the `gutenberg/<author>/` layout
the tokenizer + training pipeline consume).

Sibling of docx_to_foxgpt.py. That tool works from pandoc's structured
AST; PG plain text has *no* structure — chapters are found heuristically
from the typeset text itself. So this tool follows the same
recon → convert discipline, with per-source flags read off --inspect.

What it always does:
  * strips PG boilerplate: everything before the `*** START ***` line
    and after the `*** END ***` line, plus the Transcriber's-Notes box
    and printer/produced-by imprint lines
  * reflows PG's ~72-col hard-wrapped text back into one paragraph per
    line, blank-line separated, curly quotes preserved
  * folds sub-threshold sections forward (no near-empty files)
  * NOTE: unlike the docx tool, the gutenberg/ convention has *no*
    ALLCAPS title header — the chapter title lives only in the filename
    (verified against the existing gutenberg/thomas-clarkson files)
  * names files  en--<author>--<work>--gutenberg--<NNN>--<slug>.txt

Two modes:
  prose      (default)  chapter/sermon/dialogue split via --split-re
  scripture  (--books)  verse-numbered book split, numbers stripped,
                        kjv/-style  NN-bookslug.txt  (no header)

USAGE
  # 1. recon — see the heading candidates and pick flags:
  python3 gutenberg_to_foxgpt.py --src pg22400.txt --inspect

  # 2a. prose convert (Foxe example):
  python3 gutenberg_to_foxgpt.py --src pg22400.txt \
      --author john-foxe --work book-of-martyrs \
      --out ~/Desktop/foxgpt/gutenberg/john-foxe \
      --body-start-re '^CHAPTER I\.$' --body-start-skip 1 \
      --split-re '^CHAPTER [IVXLCDM]+\.$' --subtitle

  # 2b. scripture convert (KJV Apocrypha):
  python3 gutenberg_to_foxgpt.py --src pg124.txt --scripture \
      --out ~/Desktop/foxgpt/apocrypha \
      --books "The First Book of Esdras|The Second Book of Esdras|..."

ALWAYS run the README QC block after converting.
"""
import argparse, re, sys, unicodedata
from pathlib import Path

MIN_CHAPTER_CHARS = 800  # below this, a prose section folds forward

PG_START = re.compile(r"\*\*\*\s*START OF (THE|THIS) PROJECT GUTENBERG")
PG_END = re.compile(r"\*\*\*\s*END OF (THE|THIS) PROJECT GUTENBERG")

# generic boilerplate / typesetting noise dropped in every source
BOX = re.compile(r"[┌┐└┘├┤┬┴┼─│╔╗╚╝║═]")
IMPRINT = [
    re.compile(r"^\s*produced by\b", re.I),
    re.compile(r"^\s*transcriber.?s? note", re.I),
    re.compile(r"\bonline distributed proofread", re.I),
    re.compile(r"\bpgdp\.net\b", re.I),
    re.compile(r"\bproject gutenberg\b", re.I),
    re.compile(r"^\s*printed (by|for|in)\b", re.I),
    re.compile(r"\bprinters?,?\s+[A-Z]", ),                 # "TURNBULL ... PRINTERS, EDINBURGH"
    re.compile(r"university press", re.I),
    re.compile(r"^\s*\[?illustration", re.I),
    re.compile(r"^\s*\[?\s*\d{1,4}\s*\]?\s*$"),              # bare page number
    re.compile(r"^\s*MDCC", ),                               # roman-numeral year
    re.compile(r"^\s*footnotes?:\s*$", re.I),
    re.compile(r"^(THE END(\s+OF\s+(THE|THIS)\s+[A-Z].*)?|FINIS)\.?$"),  # printer end-of-volume colophon (ALLCAPS, full-line only)
]


def slug(s):
    s = unicodedata.normalize("NFKD", s).encode("ascii", "ignore").decode()
    s = re.sub(r"[^a-z0-9]+", "-", s.lower()).strip("-")
    return re.sub(r"-{2,}", "-", s)[:70] or "untitled"


def pg_body(lines):
    """Slice to the text between the START and END banners."""
    a = b = None
    for i, ln in enumerate(lines):
        if a is None and PG_START.search(ln):
            a = i + 1
        elif PG_END.search(ln):
            b = i
            break
    if a is None:
        sys.exit("no PG START banner found — not a Gutenberg plain-text file?")
    return lines[a:b if b is not None else len(lines)]


def is_noise(ln):
    s = ln.strip()
    if not s:
        return False
    if BOX.search(s):
        return True
    return any(p.search(s) for p in IMPRINT)


def trim_body_start(lines, start_re, skip):
    """Drop everything before the (skip+1)-th line matching start_re.
    Handles PG's TOC-then-body duplication (Foxe lists CHAPTER I. in its
    contents before the real CHAPTER I.)."""
    if not start_re:
        return lines
    rx = re.compile(start_re)
    seen = 0
    for i, ln in enumerate(lines):
        if rx.match(ln.strip()):
            if seen == skip:
                return lines[i:]
            seen += 1
    sys.exit(f"--body-start-re {start_re!r} not found {skip+1} time(s) "
             f"(found {seen})")


def clean_para(p):
    p = re.sub(r"\|([^|\n]{1,40})\|", r"\1", p)  # PG small-caps |word| markup
    p = re.sub(r"\s*\|\s*", " ", p)            # PG print-layout column rules
    p = re.sub(r"\[\d+\]", "", p)              # footnote refs [1]
    p = re.sub(r"\s+([,.;:!?])", r"\1", p)     # heal space-before-punct
    p = re.sub(r"[ \t]{2,}", " ", p)
    return p.strip()


def reflow(lines, split_re, subtitle):
    """PG hard-wrap -> [(title|None, body_text), ...].
    Blank line = paragraph break; a --split-re line = new section, and
    (if --subtitle) the next ALLCAPS line is folded into its title."""
    rx = re.compile(split_re) if split_re else None
    secs, title, paras, buf = [], None, [], []
    in_title = False

    def is_caps(s):
        return bool(s) and s == s.upper() and re.search(r"[A-Z]", s) and len(s) <= 80

    def flush_para():
        if buf:
            t = clean_para(" ".join(x.strip() for x in buf))
            if t:
                paras.append(t)
            buf.clear()

    def flush_sec():
        flush_para()
        if paras:
            secs.append((title, "\n\n".join(paras)))
        paras.clear()

    for ln in lines:
        s = ln.strip()
        if in_title:                            # fold consecutive ALLCAPS
            if not s:                           # subtitle lines into the title
                continue
            if is_caps(s) and not (rx and rx.match(s)) and len(title) < 110:
                title = f"{title} {s}".strip()
                continue
            in_title = False                    # first prose line ends the title
        if rx and rx.match(s):
            flush_sec()
            title = re.sub(r"\s*\[\d+\]", "", s).strip()
            in_title = bool(subtitle)
            continue
        if not s:
            flush_para()
            continue
        if is_noise(ln):
            continue
        buf.append(s)
    flush_sec()
    return secs


def write_prose(secs, author, work, out):
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    # fold sub-threshold sections forward
    folded, carry_t, carry_b = [], None, []
    for t, body in secs:
        merged = (carry_b + [body]) if carry_b else [body]
        if sum(len(x) for x in merged) < MIN_CHAPTER_CHARS:
            carry_b = merged
            carry_t = carry_t or t
            continue
        folded.append((carry_t or t, "\n\n".join(merged)))
        carry_t, carry_b = None, []
    if carry_b:
        if folded:
            folded[-1] = (folded[-1][0], folded[-1][1] + "\n\n" + "\n\n".join(carry_b))
        else:
            folded.append((carry_t or work, "\n\n".join(carry_b)))

    single = len(folded) == 1
    total, man = 0, []
    for i, (t, body) in enumerate(folded, 1):
        cslug = work if (single or not t) else slug(t)
        text = body.rstrip() + "\n"
        fn = f"en--{author}--{work}--gutenberg--{i:03d}--{cslug}.txt"
        (out / fn).write_text(text, encoding="utf-8")
        n = len(text.encode())
        total += n
        man.append((fn, n))
    return total, man


def write_scripture(lines, books, out):
    """Verse-numbered book split -> kjv/-style NN-slug.txt (no header,
    one verse per line, blank-line separated, C:V prefixes stripped)."""
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    names = [b.strip() for b in books if b.strip()]
    nset = {n: i for i, n in enumerate(names)}
    cur, verses, vbuf, files = None, {}, [], []
    order = []

    def flush_v():
        if vbuf:
            v = clean_para(" ".join(x.strip() for x in vbuf))
            v = re.sub(r"^\d+:\d+\s+", "", v)
            if v:
                verses.setdefault(cur, []).append(v)
            vbuf.clear()

    for ln in lines:
        s = ln.strip()
        if s in nset:                           # body book heading
            flush_v()
            cur = s
            if cur not in order:
                order.append(cur)
            continue
        if cur is None:
            continue                            # still in front-matter / contents
        if not s:
            flush_v()
            continue
        if is_noise(ln):
            continue
        # a new verse number starts a new verse even without a blank line
        if re.match(r"^\d+:\d+\s", s) and vbuf:
            flush_v()
        vbuf.append(s)
    flush_v()

    total, man = 0, []
    for name in order:
        vs = verses.get(name, [])
        if not vs:
            continue
        nn = names.index(name) + 1
        bslug = slug(re.sub(r"^the\s+", "", name, flags=re.I))
        text = "\n\n".join(vs) + "\n"
        fn = f"{nn:02d}-{bslug}.txt"
        (out / fn).write_text(text, encoding="utf-8")
        n = len(text.encode())
        total += n
        man.append((fn, n))
    return total, man


def inspect(lines):
    print(f"PG body: {len(lines)} lines\n")
    print("line  | candidate heading (short, mostly-caps, blank-flanked)")
    for i, ln in enumerate(lines):
        s = ln.strip()
        if not s or len(s) > 60 or is_noise(ln):
            continue
        prev_blank = i == 0 or not lines[i - 1].strip()
        if prev_blank and re.match(r"^[A-Z0-9][A-Z0-9 .,;:&!?“”\"'()\-]+$", s):
            print(f"{i:5d} | {s}")
    print("\n-> pick --body-start-re / --body-start-skip (skip TOC copies) "
          "and --split-re from the lines above; add --subtitle if a heading "
          "is followed by an ALLCAPS subtitle line.")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--src", required=True, help="raw PG plain-text file")
    ap.add_argument("--inspect", action="store_true")
    ap.add_argument("--out")
    ap.add_argument("--author")
    ap.add_argument("--work")
    ap.add_argument("--body-start-re", default="")
    ap.add_argument("--body-start-skip", type=int, default=0,
                    help="skip this many --body-start-re matches (TOC copies)")
    ap.add_argument("--split-re", default="",
                    help="section-boundary regex (matched on stripped line)")
    ap.add_argument("--subtitle", action="store_true",
                    help="fold an ALLCAPS line right after a heading into it")
    ap.add_argument("--drop-line-re", default="",
                    help="extra per-source junk lines to drop (e.g. pipe tables)")
    ap.add_argument("--scripture", action="store_true")
    ap.add_argument("--books", default="",
                    help="scripture mode: '|'-separated book names, in order")
    a = ap.parse_args()

    txt = Path(a.src).read_text(encoding="utf-8", errors="replace")
    raw = txt.replace("\r\n", "\n").replace("\r", "\n").split("\n")
    lines = pg_body(raw)

    if a.inspect:
        inspect(lines)
        return

    if a.drop_line_re:
        dx = re.compile(a.drop_line_re)
        lines = [ln for ln in lines if not dx.search(ln)]

    if a.scripture:
        if not (a.out and a.books):
            sys.exit("scripture mode needs --out and --books")
        names = [b.strip() for b in a.books.split("|") if b.strip()]
        # drop the contents block: start at the (skip+1)-th line that is
        # the first book name (default skip 1 = the single TOC copy).
        skip = a.body_start_skip if a.body_start_skip else 1
        lines = trim_body_start(lines, "^" + re.escape(names[0]) + r"\s*$", skip)
        total, man = write_scripture(lines, names, a.out)
    else:
        if not (a.out and a.author and a.work):
            sys.exit("prose mode needs --out, --author, --work")
        lines = trim_body_start(lines, a.body_start_re, a.body_start_skip)
        secs = reflow(lines, a.split_re, a.subtitle)
        if not secs:
            sys.exit("no sections produced — check --split-re / --body-start-re")
        total, man = write_prose(secs, a.author, a.work, a.out)

    print(f"files={len(man)} bytes={total:,} (~{total/4500:.0f}k tokens @4.5 B/tok)")
    for fn, n in man:
        print(f"  {n:8,}  {fn}")


if __name__ == "__main__":
    main()
