//! How llama-server is started, apart from the files, port and key. The eval in
//! tools/holo reads the same list, so what is measured is what ships.

pub const SERVER_ARGS: &[&str] = &[
    "-c", "16384", "--parallel", "1", "--jinja", "--no-webui", "-fa", "on", "--cache-ram", "512",
    // Measured on a crowded screen: 1024 reads and clicks as well as no limit and is quicker; 768 misses.
    "--image-max-tokens", "1024",
    // Left idle this long, the server gives the memory back.
    "--sleep-idle-seconds", "600",
    // Drafts the next words from text already in the prompt (replies copy ids and labels from the view).
    // Measured on the 37 simulated jobs: 147 to 150 s in three runs with these sizes (161 to 162 s with
    // the defaults) against 169 to 187 s without, same 34/37.
    "--spec-type", "ngram-map-k", "--spec-ngram-map-k-size-n", "3", "--spec-ngram-map-k-size-m", "12",
];
