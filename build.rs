fn main() -> anyhow::Result<()> {
    // Only build eBPF when the ebpf feature is enabled (requires nightly).
    if std::env::var("CARGO_FEATURE_EBPF").is_err() {
        return Ok(());
    }
    let metadata = cargo_metadata::MetadataCommand::new().no_deps().exec()?;
    let ambr_ebpf = metadata
        .packages
        .iter()
        .find(|p| p.name == "ambr-ebpf")
        .ok_or_else(|| anyhow::anyhow!("ambr-ebpf package not found"))?;
    let root_dir = ambr_ebpf
        .manifest_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("no parent for {:?}", ambr_ebpf.manifest_path))?;
    let package = aya_build::Package {
        name: ambr_ebpf.name.as_str(),
        root_dir: root_dir
            .as_os_str()
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("path not utf-8"))?,
        ..Default::default()
    };
    aya_build::build_ebpf([package], aya_build::Toolchain::default())?;
    Ok(())
}
