use llm::tokenizer::Tokenizer;
use std::time::Instant;

fn main() {
  let args: Vec<String> = std::env::args().collect();
  if args.len() != 4 {
    eprintln!("Usage: bpe_playground <num_merges> <train_file> <sample_text>");
    std::process::exit(1);
  }

  let num_merges: usize = args[1].parse().expect("num_merges must be a number");
  let text = std::fs::read_to_string(&args[2]).expect("could not read train file");
  let sample = &args[3];

  println!(
    "Training on {} bytes with {} merges...",
    text.len(),
    num_merges
  );
  let mut tokenizer = Tokenizer::new();

  let start = Instant::now();
  tokenizer.train(&text, num_merges);
  let elapsed = start.elapsed();

  println!("Training took: {:?}", elapsed);
  println!(
    "Vocab size: {} (256 base + {} merges)\n",
    tokenizer.vocab_size(),
    num_merges
  );

  // show learned merges (skip the 256 base bytes)
  println!("=== Learned tokens ===");
  let merged: Vec<_> = tokenizer.vocab.iter().enumerate().skip(256).collect();
  for row in merged.chunks(8) {
    let cols: Vec<_> = row
      .iter()
      .map(|(i, t)| {
        let s = format!("{}: {:?}", i, String::from_utf8_lossy(t));
        format!("{:<23}", s)
      })
      .collect();
    println!("{}", cols.join(""));
  }

  // encode sample and show the tokens
  let ids = tokenizer.encode(sample);
  println!("\n=== Encoding {:?} ===", sample);
  println!("  {} tokens: {:?}", ids.len(), ids);
  println!("  token strings:");
  for id in &ids {
    let display = String::from_utf8_lossy(&tokenizer.vocab[*id]);
    println!("    [{:>4}] {:?}", id, display);
  }

  // roundtrip check
  let decoded = tokenizer.decode(&ids);
  let roundtrip = String::from_utf8_lossy(&decoded);
  println!("\n=== Roundtrip ===");
  println!("  original: {:?}", sample);
  println!("  decoded:  {:?}", roundtrip);
  println!("  match: {}", sample.as_str() == roundtrip);
}
