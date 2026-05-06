use std::path::{Path, PathBuf};

pub struct CorpusDocument {
  pub path: PathBuf,
  pub text: String,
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
}
