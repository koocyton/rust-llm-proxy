#[tokio::main]
async fn main() {
    if let Err(e) = rust_llm_mutil_proxy::run_from_env().await {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
