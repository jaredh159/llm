use std::path::{Path, PathBuf};

pub struct CorpusDocument {
  pub path: PathBuf,
  pub text: String,
}

/// A held-out partition of the corpus.
///
/// `training` is what the training loop samples windows from and what
/// the tokenizer is trained on. `held_out` is excluded from both — it
/// only feeds the held-out eval window set, so its loss measures
/// generalization rather than memorization.
///
/// Stable across resumes: every document's bucket is derived purely
/// from its relative path, so re-walking the same directory tree puts
/// every document on the same side of the line.
pub struct CorpusSplit {
  pub training: Vec<CorpusDocument>,
  pub held_out: Vec<CorpusDocument>,
}

/// Recursively walk `root`, returning every `.txt` file as a CorpusDocument.
///
/// Documents are sorted lexicographically by their absolute path. That
/// gives a single canonical ordering regardless of which order the OS
/// hands files back from `read_dir`, which means tokenizer training and
/// the held-out partition are reproducible across machines and resumes.
pub fn read_corpus_directory(root: &Path) -> std::io::Result<Vec<CorpusDocument>> {
  let mut paths = Vec::new();
  collect_txt_paths(root, &mut paths)?;
  paths.sort();
  paths
    .into_iter()
    .map(|path| {
      let text = std::fs::read_to_string(&path)?;
      Ok(CorpusDocument { path, text })
    })
    .collect()
}

fn collect_txt_paths(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
  for entry in std::fs::read_dir(dir)? {
    let entry = entry?;
    let path = entry.path();
    let file_type = entry.file_type()?;
    if file_type.is_dir() {
      collect_txt_paths(&path, out)?;
    } else if file_type.is_file() && path.extension().and_then(|s| s.to_str()) == Some("txt") {
      out.push(path);
    }
  }
  Ok(())
}

/// Carve documents into `(training, held_out)`.
///
/// - Files whose path-relative-to-`root` starts with any of
///   `force_train_prefixes` always go into training. Use this for
///   buckets you want the model to *see* but not be *evaluated on* —
///   e.g. a stylistically different source mixed in for generalization.
/// - Every remaining file is held out iff its stable hash mod 100 is
///   below `held_out_pct`.
///
/// Stable across resumes: same input directory tree → same partition.
/// Stable as new chapters are added: a new file's bucket depends only
/// on its own path, not on the existing files.
pub fn partition_held_out(
  docs: Vec<CorpusDocument>,
  root: &Path,
  held_out_pct: u32,
  force_train_prefixes: &[&str],
) -> CorpusSplit {
  assert!(held_out_pct <= 100, "held_out_pct must be 0..=100");
  let mut training = Vec::new();
  let mut held_out = Vec::new();
  for doc in docs {
    let rel = relative_path_string(&doc.path, root);
    let forced = force_train_prefixes
      .iter()
      .any(|prefix| rel.starts_with(prefix));
    if forced {
      training.push(doc);
      continue;
    }
    let bucket = (stable_hash(rel.as_bytes()) % 100) as u32;
    if bucket < held_out_pct {
      held_out.push(doc);
    } else {
      training.push(doc);
    }
  }
  CorpusSplit { training, held_out }
}

/// Pick a deterministic subset of `docs` whose total bytes is at least
/// `target_bytes` (or the whole list if there isn't enough text).
///
/// BPE merges are statistical — merges from a representative ~5–10MB
/// subset are essentially identical to merges from the full corpus, but
/// many times faster to compute. Using this on the *training* partition
/// only (held-out files explicitly excluded by the caller) preserves
/// causal isolation between the tokenizer and the held-out eval.
///
/// The selection is sorted-by-stable-hash, so it's reproducible across
/// runs and roughly proportional across sources (a hash is uniform over
/// path-space, so a hash-sort interleaves files from every subdirectory).
pub fn tokenizer_training_subset<'a>(
  docs: &'a [CorpusDocument],
  root: &Path,
  target_bytes: usize,
) -> Vec<&'a CorpusDocument> {
  let mut indexed: Vec<(u64, &CorpusDocument)> = docs
    .iter()
    .map(|doc| {
      let rel = relative_path_string(&doc.path, root);
      (stable_hash(rel.as_bytes()), doc)
    })
    .collect();
  indexed.sort_by_key(|&(h, _)| h);

  let mut chosen = Vec::new();
  let mut acc = 0usize;
  for (_, doc) in indexed {
    chosen.push(doc);
    acc += doc.text.len();
    if acc >= target_bytes {
      break;
    }
  }
  chosen
}

/// Path of `path` relative to `root`, expressed with `/` separators
/// regardless of host OS — gives a stable hash input across platforms.
/// Falls back to the raw path string if `path` isn't under `root`.
fn relative_path_string(path: &Path, root: &Path) -> String {
  let rel = path.strip_prefix(root).unwrap_or(path);
  rel
    .components()
    .map(|c| c.as_os_str().to_string_lossy().into_owned())
    .collect::<Vec<_>>()
    .join("/")
}

/// FNV-1a 64-bit. We need a hash that's stable across processes,
/// machines, and Rust versions — the standard library's `DefaultHasher`
/// is documented as not being stable. FNV-1a is short, portable, and
/// well-distributed enough for partitioning.
fn stable_hash(bytes: &[u8]) -> u64 {
  let mut h: u64 = 0xcbf29ce484222325;
  for &b in bytes {
    h ^= b as u64;
    h = h.wrapping_mul(0x100000001b3);
  }
  h
}

pub fn read_corpus_documents(paths: &[impl AsRef<Path>]) -> std::io::Result<Vec<CorpusDocument>> {
  paths
    .iter()
    .map(|path| {
      let path = path.as_ref();
      let text = std::fs::read_to_string(path)?;
      Ok(CorpusDocument { path: path.to_path_buf(), text })
    })
    .collect()
}

pub fn corpus_paths_from_args(args: &[String]) -> Vec<PathBuf> {
  assert!(args.len() > 1, "must supply at least one path");
  args[1..].iter().map(|s| PathBuf::from(s)).collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn read_corpus_documents_reads_each_file_as_one_document() {
    let dir = std::env::temp_dir().join(format!("llm_corpus_docs_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let first = dir.join("first.txt");
    let second = dir.join("second.txt");
    std::fs::write(&first, "first document").expect("write first");
    std::fs::write(&second, "second document").expect("write second");

    let documents = read_corpus_documents(&[&first, &second]).expect("read documents");

    assert_eq!(documents.len(), 2);
    assert_eq!(documents[0].path, first);
    assert_eq!(documents[0].text, "first document");
    assert_eq!(documents[1].path, second);
    assert_eq!(documents[1].text, "second document");
  }

  #[test]
  fn corpus_paths_from_args_uses_all_explicit_paths() {
    let args = vec![
      "train".to_string(),
      "fox.txt".to_string(),
      "barclay.txt".to_string(),
      "penn.txt".to_string(),
    ];

    assert_eq!(
      corpus_paths_from_args(&args),
      vec![
        PathBuf::from("fox.txt"),
        PathBuf::from("barclay.txt"),
        PathBuf::from("penn.txt"),
      ]
    );
  }

  /// `read_corpus_directory` walks subdirectories, picks up only `.txt`
  /// files, and returns them in deterministic order.
  #[test]
  fn read_corpus_directory_walks_recursively_and_sorts_results() {
    let root = std::env::temp_dir().join(format!("llm_corpus_dir_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("a")).expect("mkdir a");
    std::fs::create_dir_all(root.join("b/c")).expect("mkdir b/c");
    std::fs::write(root.join("a/two.txt"), "two").expect("write two");
    std::fs::write(root.join("a/one.txt"), "one").expect("write one");
    std::fs::write(root.join("b/c/three.txt"), "three").expect("write three");
    // A non-.txt file in the same tree is skipped.
    std::fs::write(root.join("b/skip.md"), "skipme").expect("write skip");

    let docs = read_corpus_directory(&root).expect("scan");
    let names: Vec<_> = docs
      .iter()
      .map(|d| d.path.strip_prefix(&root).unwrap().to_string_lossy().into_owned())
      .collect();

    assert_eq!(docs.len(), 3);
    // Lexicographic sort puts "a/one.txt" < "a/two.txt" < "b/c/three.txt".
    let expected_order = if names[0].contains('\\') {
      vec!["a\\one.txt", "a\\two.txt", "b\\c\\three.txt"]
    } else {
      vec!["a/one.txt", "a/two.txt", "b/c/three.txt"]
    };
    assert_eq!(names, expected_order);
  }

  /// `partition_held_out` puts files under any `force_train_prefixes`
  /// entry into training unconditionally, regardless of their hash.
  #[test]
  fn partition_held_out_force_train_prefixes_never_held_out() {
    let docs = vec![
      doc_at("flp/foo.txt"),
      doc_at("flp/bar.txt"),
      doc_at("jason/a.txt"),
      doc_at("jason/b.txt"),
      doc_at("kjv/01.txt"),
    ];
    // 100% held-out rate to prove the carve-out really is unconditional:
    // every non-jason file should land in held_out, every jason file in
    // training.
    let split = partition_held_out(docs, Path::new(""), 100, &["jason/"]);

    let training_paths: Vec<_> = split
      .training
      .iter()
      .map(|d| d.path.to_string_lossy().into_owned())
      .collect();
    assert_eq!(training_paths, vec!["jason/a.txt", "jason/b.txt"]);

    let held_out_paths: Vec<_> = split
      .held_out
      .iter()
      .map(|d| d.path.to_string_lossy().into_owned())
      .collect();
    assert_eq!(held_out_paths, vec!["flp/foo.txt", "flp/bar.txt", "kjv/01.txt"]);
  }

  /// At held_out_pct=0, no non-forced file is held out either —
  /// everything lands in training. (Boundary check on the hash modulus.)
  #[test]
  fn partition_held_out_pct_zero_keeps_everything_in_training() {
    let docs = vec![doc_at("flp/foo.txt"), doc_at("kjv/01.txt"), doc_at("jason/a.txt")];
    let split = partition_held_out(docs, Path::new(""), 0, &["jason/"]);
    assert_eq!(split.training.len(), 3);
    assert_eq!(split.held_out.len(), 0);
  }

  /// Same input → same partition, every time. Critical for resume to
  /// land on the same eval set as the original run.
  #[test]
  fn partition_held_out_is_deterministic() {
    let make = || {
      vec![
        doc_at("flp/01.txt"),
        doc_at("flp/02.txt"),
        doc_at("flp/03.txt"),
        doc_at("flp/04.txt"),
        doc_at("flp/05.txt"),
        doc_at("flp/06.txt"),
        doc_at("flp/07.txt"),
        doc_at("flp/08.txt"),
        doc_at("flp/09.txt"),
        doc_at("flp/10.txt"),
      ]
    };
    let a = partition_held_out(make(), Path::new(""), 30, &[]);
    let b = partition_held_out(make(), Path::new(""), 30, &[]);
    let names_of = |split: &CorpusSplit| -> (Vec<String>, Vec<String>) {
      (
        split
          .training
          .iter()
          .map(|d| d.path.to_string_lossy().into_owned())
          .collect(),
        split
          .held_out
          .iter()
          .map(|d| d.path.to_string_lossy().into_owned())
          .collect(),
      )
    };
    assert_eq!(names_of(&a), names_of(&b));
  }

  /// `tokenizer_training_subset` picks files until accumulated bytes
  /// reach the target — so the actual subset size is target_bytes plus
  /// at most one document. Determinism check: same input → same subset
  /// in the same order.
  #[test]
  fn tokenizer_training_subset_meets_target_and_is_deterministic() {
    let docs = vec![
      doc_with_size("a.txt", 100),
      doc_with_size("b.txt", 100),
      doc_with_size("c.txt", 100),
      doc_with_size("d.txt", 100),
      doc_with_size("e.txt", 100),
    ];

    let subset = tokenizer_training_subset(&docs, Path::new(""), 250);
    let total: usize = subset.iter().map(|d| d.text.len()).sum();
    assert!(total >= 250, "expected >= 250 bytes, got {total}");
    // 250-byte target with 100-byte docs needs 3 docs (300 bytes).
    assert_eq!(subset.len(), 3);

    // Determinism: same input list → same chosen subset, same order.
    let again = tokenizer_training_subset(&docs, Path::new(""), 250);
    let names_a: Vec<_> = subset.iter().map(|d| d.path.to_string_lossy().into_owned()).collect();
    let names_b: Vec<_> = again.iter().map(|d| d.path.to_string_lossy().into_owned()).collect();
    assert_eq!(names_a, names_b);
  }

  /// If the corpus is smaller than the target, we just take everything.
  #[test]
  fn tokenizer_training_subset_returns_everything_when_corpus_undersized() {
    let docs = vec![doc_with_size("a.txt", 50), doc_with_size("b.txt", 50)];
    let subset = tokenizer_training_subset(&docs, Path::new(""), 1_000);
    assert_eq!(subset.len(), 2);
  }

  fn doc_at(rel_path: &str) -> CorpusDocument {
    CorpusDocument { path: PathBuf::from(rel_path), text: String::new() }
  }

  fn doc_with_size(rel_path: &str, bytes: usize) -> CorpusDocument {
    CorpusDocument {
      path: PathBuf::from(rel_path),
      text: "x".repeat(bytes),
    }
  }
}
