//! Read a database and write it to standard output.
fn main() {
    let path = std::env::args().nth(1).expect("usage: roundtrip FILE");
    let t = std::time::Instant::now();
    let (snap, warnings) = moo_core::dbio::load(path.as_ref()).unwrap();
    warnings.iter().for_each(|w| eprintln!("warning: {w}"));
    eprintln!("loaded {} objects in {:?}", snap.objects.len(), t.elapsed());
    snap.write(&mut std::io::BufWriter::new(std::io::stdout())).unwrap();
}
