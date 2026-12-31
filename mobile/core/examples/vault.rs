//! For tests on a computer: answers the one request on standard input.
//! `vault <file> <key as 64 hex digits>`, or `vault work` for work on files.
use std::io::Read;

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let mut request = String::new();
    std::io::stdin()
        .read_to_string(&mut request)
        .expect("a request");
    if arguments[1] == "work" {
        return println!("{}", hichat_mobile_core::work(&request));
    }
    let mut key = [0; 32];
    for (at, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&arguments[2][at * 2..at * 2 + 2], 16).expect("a hex key");
    }
    match hichat_mobile_core::open(&arguments[1], &key) {
        Ok(()) => println!("{}", hichat_mobile_core::call(&arguments[1], &request)),
        Err(code) => println!("{}", serde_json::json!({ "error": code })),
    }
}
