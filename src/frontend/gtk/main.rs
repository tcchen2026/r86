//! Linux desktop frontend. Other targets can still build the package with all features.
#[cfg(target_os = "linux")]
mod app;

fn main() {
    #[cfg(target_os = "linux")]
    if let Err(error) = app::run() {
        eprintln!("r86: {error}");
        std::process::exit(1);
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("r86-gtk requires Linux");
        std::process::exit(1);
    }
}
