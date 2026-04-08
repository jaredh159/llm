use llm::generate::generate;
use llm::gpt::Gpt;
use llm::tokenizer::Tokenizer;

fn main() {
  let args: Vec<String> = std::env::args().collect();
  if args.len() < 4 {
    eprintln!("Usage: generate_playground <num_merges> <train_file> <prompt> [num_tokens]");
    std::process::exit(1);
  }

  let num_merges: usize = args[1].parse().expect("num_merges must be a number");
  let text = std::fs::read_to_string(&args[2]).expect("could not read train file");
  let prompt = &args[3];
  let num_tokens: usize = args.get(4).map(|s| s.parse().unwrap()).unwrap_or(20);

  // Train tokenizer
  println!("Training tokenizer with {} merges...", num_merges);
  let mut tokenizer = Tokenizer::new();
  tokenizer.train(&text, num_merges);
  let vocab_size = tokenizer.vocab_size();
  println!("Vocab size: {}", vocab_size);

  // Create model (tiny — just enough to run)
  let d_model = 32;
  let num_heads = 2;
  let d_ff = 64;
  let num_layers = 2;
  let max_seq_len = 128;
  let model = Gpt::new(
    vocab_size,
    max_seq_len,
    d_model,
    num_heads,
    d_ff,
    num_layers,
  );

  // Encode prompt
  let token_ids = tokenizer.encode(prompt);
  println!("Prompt: {:?}", prompt);
  println!("Encoded: {:?} ({} tokens)", token_ids, token_ids.len());

  // Generate
  println!("\nGenerating {} tokens...\n", num_tokens);
  let mut rng_state: u64 = 42;
  let mut rand_fn = || -> f32 {
    rng_state ^= rng_state << 13;
    rng_state ^= rng_state >> 7;
    rng_state ^= rng_state << 17;
    (rng_state as f32) / (u64::MAX as f32)
  };

  let result = generate(&model, &token_ids, num_tokens, &mut rand_fn);

  // Decode and display
  let output_bytes = tokenizer.decode(&result);
  let output = String::from_utf8_lossy(&output_bytes);
  println!("=== Output ===");
  println!("{}", output);
}
