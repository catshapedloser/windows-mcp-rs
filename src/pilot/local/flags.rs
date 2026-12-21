//! How llama-server is started, apart from the files, port and key. The eval in
//! tools/holo reads the same list, so what is measured is what ships.

pub const SERVER_ARGS: &[&str] = &[
    "-c", "16384", "--parallel", "1", "--jinja", "--no-webui",
    // Apple Silicon Metal 4 full GPU offload + symmetric f16 KV cache (76.15 tok/s on M5 Pro, zero KV quant drift).
    // 2048 MiB cache-ram prevents 736+ MiB multimodal prompt states from skipping prompt caching on every turn.
    "-ngl", "99", "-fa", "on", "--cache-type-k", "f16", "--cache-type-v", "f16", "--cache-ram", "2048",
    // Measured on real Apple M5 Pro Metal 4 4K ScreenSpot-Pro A/B: 2048 lifts 2-look from 25/40 -> 30/40
    // (+12.5 pts) while running faster per item (4,371 ms vs 4,895 ms at 1024).
    "--image-max-tokens", "2048",
    // Left idle this long, the server gives the memory back.
    "--sleep-idle-seconds", "600",
    // Drafts the next words from text already in the prompt (replies copy ids and labels from the view).
    // Measured on the 37 simulated jobs: 147 to 150 s in three runs with these sizes (161 to 162 s with
    // the defaults) against 169 to 187 s without, same 34/37.
    "--spec-type", "ngram-map-k", "--spec-ngram-map-k-size-n", "3", "--spec-ngram-map-k-size-m", "12",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_v096_llama_server_cache_ram_is_2048_and_image_max_tokens_2048() {
        let pair = |flag: &str| {
            SERVER_ARGS
                .windows(2)
                .find(|w| w[0] == flag)
                .map(|w| w[1])
        };
        assert_eq!(pair("--cache-ram"), Some("2048"));
        assert_eq!(pair("--image-max-tokens"), Some("2048"));
    }
}
