use chnroutes::{Result, Source, Target};

/// Export the Linux scripts for the APNIC source and print their size.
///
/// This example only reads the source data; it does not touch the routing table.
#[tokio::main]
async fn main() -> Result<()> {
    let source = Source::default();
    let (up, down) = Target::Linux.export_str(&source).await?;
    println!("up script: {} lines", up.lines().count());
    println!(
        "down script: {} lines",
        down.map_or(0, |script| script.lines().count())
    );
    Ok(())
}
