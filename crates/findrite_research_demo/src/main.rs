//! `findrite_research_demo [--port 3300] [--data-dir DIR]`

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let config = match findrite_research_demo::config_from_args(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let app = match findrite_research_demo::build(config, None) {
        Ok(app) => app,
        Err(e) => {
            eprintln!("could not start: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = findrite_research_demo::serve(app).await {
        eprintln!("server stopped: {e}");
        std::process::exit(1);
    }
}
