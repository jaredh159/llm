# corpus-tools

Tooling for turning source documents into foxgpt-style training corpus
files (the `~/Desktop/foxgpt/<source>/` per-chapter `.txt` layout that
the tokenizer + training pipeline consume). Not part of the Rust build;
pure content plumbing.

## `docx_to_foxgpt.py`

Converts a `.docx` of archaic-English works into clean per-chapter
plain-text files matching the existing `flp/` convention:

```
en--<author>--<work>--original--<NNN>--<chapter-slug>.txt
```
ALLCAPS title header, blank line, then one paragraph per line,
blank-line separated, curly quotes preserved.

It works from pandoc's **JSON AST**, not markdown/gfm (those mangle and
drop headings). That's what makes the cleanups exact:

- every `Table` block dropped (cover-page TOCs are tables)
- every `Note` inline dropped (footnotes / scholarly apparatus)
- multi-line / consecutive headings merged into one title
- `H1` = book, deeper headings = chapters
- publisher imprints + title-page fragments filtered from the front of
  each section (salutations like `My Dear Friend,` are preserved)
- inline `{scripture}` / `{page}` / `{cite}` brace spans removed
- sub-threshold fragments folded forward (no near-empty files)

### Prerequisites

`pandoc` (3.x) and `python3` on PATH. No Python packages needed.

### Workflow — two steps per source

**1. Recon.** Every docx is structured a little differently. Look first:

```sh
python3 corpus-tools/docx_to_foxgpt.py --docx BOOK.docx --inspect
```

This prints the block-type counts and the full heading map (index,
level, title, first body line). From it you decide:

- `--skip-leading-blocks N` — how many cover/title-page/TOC blocks to
  drop before the first real book `H1`.
- `--work-slugs` — one tidy slug per `H1` book, in document order.
  Omit it to auto-slug from the book titles (a count mismatch warns and
  falls back to auto-slug — it never crashes).

**2. Convert.**

```sh
python3 corpus-tools/docx_to_foxgpt.py --docx BOOK.docx \
    --author <author-slug> --out ~/Desktop/foxgpt/<source> \
    --skip-leading-blocks N \
    --work-slugs slug1,slug2,...
```

Prints a manifest (per-file bytes) and a token estimate
(`bytes / 4.5`, the corpus's measured density for this register).

### Worked example — William Law (reproducible)

848 KB docx → 43 files, ~554k tokens, deployed to `~/Desktop/foxgpt/law`:

```sh
python3 corpus-tools/docx_to_foxgpt.py \
  --docx "$HOME/Downloads/All William Law Books.docx" \
  --author william-law --out "$HOME/Desktop/foxgpt/law" \
  --skip-leading-blocks 3 \
  --work-slugs demonstration-of-errors,grounds-of-regeneration,answer-to-dr-trapp,an-appeal,spirit-of-prayer,way-to-divine-knowledge,spirit-of-love,confutation-of-warburton,collection-of-letters,justification-by-faith-and-works,address-to-the-clergy
```

## `gutenberg_to_foxgpt.py`

Ingests Project Gutenberg **plain-text** ebooks into the
`gutenberg/<author>/` no-header convention (the chapter title lives only
in the filename, body is one paragraph per line — verified against the
existing `gutenberg/thomas-clarkson` files). Different path from the
docx tool: PG text is heuristic plain text, not a styled AST.

It slices the `*** START/END OF THE PROJECT GUTENBERG ***` band, drops
the Transcriber's-Note box and imprint noise, reflows the ~72-col
hard-wrap back to one-paragraph-per-line, then either:

- **prose** (default) — splits on `--split-re`, folding a following
  ALLCAPS subtitle into the title with `--subtitle`; sub-threshold
  sections fold forward (`MIN_CHAPTER_CHARS`).
- **scripture** (`--books`) — splits a verse-numbered work into
  `kjv/`-style `NN-bookslug.txt`, stripping `c:v ` numbers.

PG access is robot-policy bound: no site scraping (IP block); fetch from
the machine-readable catalog / mirrors with `wget -w 2` and an
identifying User-Agent.

### Workflow — recon, then convert

```sh
# 1. recon: see heading candidates, pick --body-start-re / --split-re
python3 corpus-tools/gutenberg_to_foxgpt.py --src /tmp/pg_raw/pg22400.txt --inspect
```

`--body-start-re` (+ `--body-start-skip N` for TOC copies) drops all
front matter — title page, contents, and any tabular reference matter
(e.g. the BCP's kalendar / lectionary tables) — by landing on the first
real body heading. `--split-re` is anchored on the *full* distinctive
heading phrase so repeated sub-headings (`THE COLLECT.`, `The Epistle.`)
don't shatter a section.

### Worked examples (reproducible)

All five PG sources, ~1.08M tokens total, deployed under
`~/Desktop/foxgpt/`:

```sh
# Foxe — Book of Martyrs (abridged; PG has no unabridged). Source's own
# body chapter numerals are irregular (duplicate XII, later IX) — the
# tool reproduces them faithfully; not a bug.
python3 corpus-tools/gutenberg_to_foxgpt.py --src /tmp/pg_raw/pg22400.txt \
  --author john-foxe --work book-of-martyrs \
  --out ~/Desktop/foxgpt/gutenberg/john-foxe \
  --body-start-re '^CHAPTER I\.$' --body-start-skip 1 \
  --split-re '^CHAPTER [IVXLCDM]+\.$' --subtitle

# Boehme — Dialogues on the Supersensual Life
python3 corpus-tools/gutenberg_to_foxgpt.py --src /tmp/pg_raw/pg33742.txt \
  --author jacob-boehme --work supersensual-life \
  --out ~/Desktop/foxgpt/gutenberg/jacob-boehme \
  --body-start-re '^DIALOGUE I$' \
  --split-re '^DIALOGUE [IVXLCDM]+$' --subtitle

# Wesley — Sermons vols 1-3 (pg59743/63452/63909), one run per volume.
# vol1 starts at SERMON I so its body-start anchor is that exact
# heading (skip 1 TOC copy). vol2/vol3 start mid-numbering (XVII /
# XXXI), so the body-start anchor is the general split pattern and
# --body-start-skip = the count of TOC heading copies (14 / 17).
SPLIT='^SERMON [^IVXLCDM\n]*[IVXLCDM]+\.(\[\d+\])?$'
python3 corpus-tools/gutenberg_to_foxgpt.py --src /tmp/pg_raw/pg59743.txt \
  --author john-wesley --work sermons-volume-1 \
  --out ~/Desktop/foxgpt/gutenberg/john-wesley \
  --body-start-re '^SERMON I\.(\[\d+\])?$' --body-start-skip 1 \
  --split-re "$SPLIT" --subtitle
python3 corpus-tools/gutenberg_to_foxgpt.py --src /tmp/pg_raw/pg63452.txt \
  --author john-wesley --work sermons-volume-2 \
  --out ~/Desktop/foxgpt/gutenberg/john-wesley \
  --body-start-re "$SPLIT" --body-start-skip 14 \
  --split-re "$SPLIT" --subtitle
python3 corpus-tools/gutenberg_to_foxgpt.py --src /tmp/pg_raw/pg63909.txt \
  --author john-wesley --work sermons-volume-3 \
  --out ~/Desktop/foxgpt/gutenberg/john-wesley \
  --body-start-re "$SPLIT" --body-start-skip 17 \
  --split-re "$SPLIT" --subtitle

# Book of Common Prayer — body starts at the first `THE ORDER FOR`
# (line 2907); no TOC copy of that anchor, so all front matter incl.
# kalendar/lectionary TABLES is dropped. Broad anchored split-re so the
# church-year propers and the Coverdale Psalter become their own docs.
python3 corpus-tools/gutenberg_to_foxgpt.py --src /tmp/pg_raw/pg29622.txt \
  --author church-of-england --work book-of-common-prayer \
  --out ~/Desktop/foxgpt/gutenberg/church-of-england \
  --body-start-re '^THE ORDER FOR$' --body-start-skip 0 \
  --split-re '^(THE ORDER FOR|THE ORDER OF CONFIRMATION|THE LITANY$|PRAYERS AND THANKSGIVINGS$|THE COLLECTS EPISTLES AND GOSPELS$|THE MINISTRATION OF|THE FORM OF SOLEMNIZATION|THE FORM OF ORDAINING|THE FORM AND MANNER|THE COMMUNION OF THE SICK$|THE PSALMS OF DAVID$|AT MORNING PRAYER$|FORMS OF PRAYER)' \
  --subtitle

# KJV Apocrypha (scripture mode; verified KJV-register, not modern)
python3 corpus-tools/gutenberg_to_foxgpt.py --src /tmp/pg_raw/pg124.txt \
  --scripture --out ~/Desktop/foxgpt/apocrypha \
  --books "The First Book of Esdras|The Second Book of Esdras|The Book of Tobit|The Book of Judith|The Wisdom of Solomon|The Wisdom of Jesus the Son of Sirach|The Book of Baruch|The First Book of the Maccabees|The Second Book of the Maccabees"
```

Manifest: Foxe 23 / Boehme 4 / BCP 20 / Wesley 47 / Apocrypha 9 files.
BCP's propers (348 KB) and Psalter (248 KB) stay as single large docs —
both are coherent natural units; per-Sunday splitting would shatter the
propers into ~100 fragments. Coarse split is cosmetic: EOS lands at the
file boundary, which is all training cares about.

### PG-specific QC notes

Beyond the standard checklist below, PG plain text needs:

- **Print-layout column rules** — some PG texts (the BCP propers) keep
  the printed page's marginal rule as literal `|` chars that reflow
  mid-sentence. `clean_para` strips them after the paired-`|`
  small-caps rule. QC: `grep -rh '|' *.txt | wc -l` → `0`.
- **Lectionary / kalendar tables** — never split these into prose;
  drop them via `--body-start-re`. QC:
  `grep -rlnE 'HATH X+ DAYS|PROPER LESSONS|THE KALENDAR' .` → none.
- **Printer's end-of-volume colophon** — a trailing ALLCAPS
  `THE END OF THE SECOND VOLUME.` / `FINIS` line sticks to the last
  section (no heading after it to split on). Dropped by an `IMPRINT`
  pattern (full-line ALLCAPS only, so mid-prose "the end of" is safe).
  QC: `grep -rnE '^(THE END|FINIS)' .` → none.
- **Irregular source numerals** — abridgments (Foxe) can have
  duplicate/out-of-order chapter numerals in the body itself. The tool
  reproduces the source faithfully; verify against the raw `--inspect`
  heading map rather than assuming a split bug.

## Per-source tuning checklist

The pipeline structure is general; two things are register/source
specific and live near the top of the script:

- **`CHAPTER_PAT`** — what counts as a chapter heading vs. a subtitle
  to merge into the title. Currently knows
  `Chapter / Letter / Dialogue / Part …`. Add a source's section word
  if it uses something else (e.g. `Sermon`, `Discourse`, `Book`).
- **`IMPRINT_PATS`** — title-page noise to strip from the front of a
  section: London printers, `Printed for …`, bare years, `M.A.`,
  `Pater-noster`, split-title fragments. Add patterns if a new source's
  imprints leak through (the QC grep below will show them).

`MIN_CHAPTER_CHARS` (800) is the fold-forward threshold: anything
shorter folds into the next section so there are no near-empty files.
Genuine short standalone pieces (short letters, brief introductions)
sit above it; tune only if a source's real units are smaller.

## QC checklist — run after every conversion

These are the exact checks used for the Law conversion. From the output
dir (`cd ~/Desktop/foxgpt/<source>`):

```sh
grep -rhoE '\{[^}]{1,40}\}' . | wc -l            # brace spans      -> 0
grep -rcE '\[\^|\^\]' . | grep -v ':0'            # footnote markers -> none
grep -rnE 'Pater-?noster|Printed for|^No\. *[0-9].*[0-9]{4}' .  # imprint leaks -> none
grep -rnE '(\{\.|::: |~~|^#{1,6} | \| )' .        # pandoc artifacts -> none
grep -rnE ' [,.;:!?]'  .                          # space-before-punct -> none (headers excepted)
find . -name '*.txt' -size 0                      # empty files      -> none
python3 -c "import pathlib;[p.read_bytes().decode('utf-8') for p in pathlib.Path('.').glob('*.txt')]"  # valid UTF-8
for f in *.txt; do sed -n '3p' "$f"; done         # eyeball: real prose, not front-matter leaks
```

Also eyeball a few full files (head + tail + a mid-file) for coherence
and that paragraphs are single lines.

> `file *.txt` may report files starting with the word "PART" as
> "Par archive data" — a magic-byte false positive, not an encoding
> problem. Confirm with the UTF-8 decode check above.

## Known limitations

- AST heading levels are only as good as the docx's styling. A source
  with no real heading styles (everything one flat stream) won't split;
  inspect first.
- A short editorial preface folded into the next chapter keeps the
  *preface's* title in the filename though the body is preface+chapter
  — cosmetic only (header is just the first text line; EOS still lands
  at file boundary, which is all training cares about).
- One brick at a time: ~554k tokens (Law) is ~2.8% of the current
  ~88 MB corpus. See `agent.ledger.2.md` for the data-scaling math.
