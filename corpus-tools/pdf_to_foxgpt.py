#!/usr/bin/env python3
"""pdf_to_foxgpt.py — ingest an OCR'd scanned-book PDF into the foxgpt
corpus format, reusing gutenberg_to_foxgpt.py's validated reflow/clean
pipeline. Difference vs the PG tool: source is `pdftotext` output (no
PG START/END band), so the boilerplate (Google/IA digitization notice,
library stamps, title page, scan furniture) is dropped via
`--body-start-re` instead of the PG-band slice, and page furniture
(form-feeds, bare page-number lines, end-of-line hyphenation) is
normalized first.

Single-file-per-work by default (coarse split is cosmetic for training
— EOS lands at the file boundary); pass --split-re for chapter files.

USAGE
  python3 pdf_to_foxgpt.py --pdf F.pdf --inspect          # pick anchor
  python3 pdf_to_foxgpt.py --pdf F.pdf --author a --work w \
      --body-start-re '^CHAPTER I' --out ~/Desktop/foxgpt/intake \
      [--title "ALLCAPS HEADER"] [--split-re '^CHAPTER ']
"""
import argparse, re, subprocess, sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from gutenberg_to_foxgpt import (  # reuse the validated pipeline
    trim_body_start, reflow, slug, MIN_CHAPTER_CHARS,
)


def pdf_lines(pdf):
    r = subprocess.run(["pdftotext", "-q", "-layout", str(pdf), "-"],
                        capture_output=True)
    if r.returncode != 0:
        r = subprocess.run(["pdftotext", "-q", str(pdf), "-"],
                            capture_output=True)
    t = r.stdout.decode("utf-8", "replace")
    t = t.replace("\f", "\n")                       # page breaks -> blank
    raw = t.split("\n")
    out = []
    for ln in raw:
        s = ln.rstrip()
        st = s.strip()
        if re.fullmatch(r"[\dIVXLCivxlc.\-—\s]{0,8}", st):  # bare page no.
            out.append("")
            continue
        out.append(s)
    # de-hyphenate OCR end-of-line word breaks: "con-\nfessed" -> "confessed"
    joined, i = [], 0
    while i < len(out):
        ln = out[i]
        m = re.search(r"(\w)-$", ln)
        if m and i + 1 < len(out) and re.match(r"[a-z]", out[i + 1].strip()):
            nxt = out[i + 1].strip()
            head, _, tail = nxt.partition(" ")
            joined.append(ln[:-1] + head)
            out[i + 1] = tail
            i += 1
            continue
        joined.append(ln)
        i += 1
    return joined


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--pdf", required=True)
    ap.add_argument("--inspect", action="store_true")
    ap.add_argument("--out")
    ap.add_argument("--author")
    ap.add_argument("--work")
    ap.add_argument("--title", help="ALLCAPS header (default: from --work)")
    ap.add_argument("--body-start-re", default="")
    ap.add_argument("--body-start-skip", type=int, default=0)
    ap.add_argument("--split-re", default="")
    ap.add_argument("--subtitle", action="store_true")
    a = ap.parse_args()

    lines = pdf_lines(a.pdf)

    if a.inspect:
        shown = 0
        for i, ln in enumerate(lines):
            s = ln.strip()
            if s and len(s) > 3:
                print(f"[{i:5d}] {s[:90]}")
                shown += 1
                if shown >= 60:
                    break
        print("\n-> pick --body-start-re = the first real body line "
              "(past Google/IA notice, library stamps, title page).")
        return
    if not (a.out and a.author and a.work):
        sys.exit("--out, --author, --work required unless --inspect")

    lines = trim_body_start(lines, a.body_start_re, a.body_start_skip)
    secs = reflow(lines, a.split_re, a.subtitle)
    if not secs:
        sys.exit("no body produced — check --body-start-re")

    title = (a.title or a.work.replace("-", " ")).upper()
    # single-file unless --split-re carved real sections
    if not a.split_re or len(secs) <= 1:
        body = "\n\n".join(b for _, b in secs)
        out = Path(a.out)
        out.mkdir(parents=True, exist_ok=True)
        text = title + "\n\n" + body.rstrip() + "\n"
        fn = f"en--{a.author}--{a.work}--original--001--{a.work}.txt"
        (out / fn).write_text(text, encoding="utf-8")
        n = len(text.encode())
        print(f"files=1 bytes={n:,} (~{n/4500:.0f}k tokens @4.5 B/tok)")
        print(f"  {n:8,}  {fn}")
        return

    # multi-section: fold sub-threshold forward, ALLCAPS chapter headers
    folded, ct, cb = [], None, []
    for t, body in secs:
        merged = (cb + [body]) if cb else [body]
        if sum(len(x) for x in merged) < MIN_CHAPTER_CHARS:
            cb, ct = merged, ct or t
            continue
        folded.append((ct or t, "\n\n".join(merged)))
        ct, cb = None, []
    if cb:
        if folded:
            folded[-1] = (folded[-1][0], folded[-1][1] + "\n\n" + "\n\n".join(cb))
        else:
            folded.append((ct or a.work, "\n\n".join(cb)))

    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    total, man = 0, []
    for i, (t, body) in enumerate(folded, 1):
        cslug = slug(t) if t else a.work
        hdr = (t or title).strip().upper()
        text = hdr + "\n\n" + body.rstrip() + "\n"
        fn = f"en--{a.author}--{a.work}--original--{i:03d}--{cslug}.txt"
        (out / fn).write_text(text, encoding="utf-8")
        n = len(text.encode())
        total += n
        man.append((fn, n))
    print(f"files={len(man)} bytes={total:,} (~{total/4500:.0f}k tokens @4.5 B/tok)")
    for fn, sz in man:
        print(f"  {sz:8,}  {fn}")


if __name__ == "__main__":
    main()
