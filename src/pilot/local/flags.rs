//! How llama-server is started, apart from the files, port and key. The eval in
//! tools/holo reads the same list, so what is measured is what ships.

pub const SERVER_ARGS: &[&str] = &[
    "-c", "16384", "--parallel", "1", "--jinja", "--no-webui", "-fa", "on", "--cache-ram", "512",
    // Measured on a crowded screen: 1024 reads and clicks as well as no limit and is quicker; 768 misses.
    "--image-max-tokens", "1024",
    // Left idle this long, the server gives the memory back.
    "--sleep-idle-seconds", "600",
];
