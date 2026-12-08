use bumpalo::Bump;
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use indexmap::IndexMap;
use petgraph::algo::{dijkstra, kosaraju_scc, toposort};
use petgraph::graph::DiGraph;
use pulldown_cmark::{Options, Parser, html};
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use std::io::{Read as _, Write as _};

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Manifest {
    name: String,
    workers: u32,
    features: Vec<String>,
    stages: IndexMap<String, u32>,
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn main() {
    let md = "# Sabi Build Report\n\n| Stage | Units | Status |\n|---|---:|---|\n| analyse | 15 | **ok** |\n| emit | 52 | `opt+lto` |\n| link | 1 | *libwild* |\n\n- Pure WASI\n- Parallel Web Workers\n";
    let mut html_out = String::new();
    let parser = Parser::new_ext(md, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH);
    html::push_html(&mut html_out, parser);

    let mut payload = Vec::new();
    for i in 0_u32..48 {
        payload.extend_from_slice(html_out.as_bytes());
        payload.extend_from_slice(&i.to_le_bytes());
    }

    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&payload).expect("compress write");
    let compressed = enc.finish().expect("compress finish");
    let mut dec = ZlibDecoder::new(compressed.as_slice());
    let mut restored = Vec::new();
    dec.read_to_end(&mut restored).expect("decompress");
    assert_eq!(restored, payload);

    let raw_toml = r#"
name = "sabi"
workers = 8
features = ["simd128", "opt-lto", "rmeta-pipelining"]

[stages]
analyse = 15
emit = 52
link = 1
"#;
    let parsed: Manifest = toml::from_str(raw_toml).expect("parse toml");
    let serialized = toml::to_string(&parsed).expect("serialize toml");
    let reparsed: Manifest = toml::from_str(&serialized).expect("reparse toml");
    assert_eq!(parsed, reparsed);

    let mut g = DiGraph::<&str, u32>::new();
    let n0 = g.add_node("core");
    let n1 = g.add_node("memchr");
    let n2 = g.add_node("regex_syntax");
    let n3 = g.add_node("aho_corasick");
    let n4 = g.add_node("regex_automata");
    let n5 = g.add_node("regex");
    g.extend_with_edges([
        (n0, n1, 2),
        (n0, n2, 5),
        (n1, n3, 3),
        (n1, n4, 4),
        (n2, n4, 6),
        (n3, n4, 2),
        (n4, n5, 3),
    ]);
    let topo = toposort(&g, None).expect("dag toposort");
    let dists = dijkstra(&g, n0, Some(n5), |e| *e.weight());
    let sccs = kosaraju_scc(&g);

    let bump = Bump::new();
    let mut small: SmallVec<[u64; 8]> = SmallVec::new();
    for node in &topo {
        let label = bump.alloc_str(g[*node]);
        small.push(fnv1a(label.as_bytes()));
    }

    println!("html_bytes={} html_hash={:016x}", html_out.len(), fnv1a(html_out.as_bytes()));
    println!("zlib_raw={} zlib_comp={} restored_ok=true", payload.len(), compressed.len());
    println!("toml_hash={:016x}", fnv1a(serialized.as_bytes()));
    println!("graph_topo={} dist_n5={} sccs={} small_xor={:016x}", topo.len(), dists[&n5], sccs.len(), small.iter().fold(0_u64, |a, b| a ^ b));
}
