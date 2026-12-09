git pull
export RUSTFLAGS='-C target-cpu=native'
cargo build --color=always --release
