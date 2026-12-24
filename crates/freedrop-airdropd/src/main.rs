fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    {
        freedrop_airdropd::windows::main()
    }
    #[cfg(not(windows))]
    {
        eprintln!(
            "freedrop-airdropd runs on Windows; on Linux, AWDL needs no card \
             takeover (docs/AIRDROP.md section 4.3, not done yet)"
        );
        std::process::ExitCode::FAILURE
    }
}
