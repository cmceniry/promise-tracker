
# API server targets
[working-directory: './api']
build-backend:
    cargo build --release

[working-directory: './api']
run-dev:
    cargo run -- --dev

# Leptos frontend targets
[working-directory: './frontend']
build-leptos:
    trunk build --release

[working-directory: './frontend']
dev-leptos:
    trunk serve
