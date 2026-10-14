use super::*;
use std::hint::black_box;

fn assert_small(
    document: &dreamvm_bif_traits::NifLoadTermDocument,
    node: NifLoadTermNodeId,
    expected: i64,
) {
    assert_eq!(
        document.kind(node),
        Some(&NifLoadTermNodeKind::Small(expected))
    );
}

#[test]
#[ignore = "fixed-work selected NIF decoder; run explicitly under pinned perf stat"]
fn selected_nif_decode() {
    let case = std::env::var("DREAM_NIF_ETF_CASE").unwrap();
    let iterations: usize = std::env::var("DREAM_ETF_PERF_ITERS")
        .unwrap()
        .parse()
        .unwrap();
    assert!(iterations > 0);
    let mut parts = case.split('-');
    let shape = parts.next().unwrap();
    let width: usize = parts.next().unwrap().parse().unwrap();
    let safe = parts.next() == Some("safe");
    let mut bytes = vec![131];
    match shape {
        "binary" => {
            assert!(width > 0 && width <= 32 * 1024 * 1024 - 6);
            bytes.push(109);
            bytes.extend_from_slice(&(width as u32).to_be_bytes());
            bytes.resize(width + 6, 0x5a);
        }
        "tuple" => {
            assert!(width > 0 && width <= 65536);
            bytes.push(105);
            bytes.extend_from_slice(&(width as u32).to_be_bytes());
            for n in 0..width {
                bytes.extend_from_slice(&[97, (n % 31) as u8]);
            }
        }
        "map" => {
            assert!(width > 0 && width <= 65536);
            bytes.push(116);
            bytes.extend_from_slice(&(width as u32).to_be_bytes());
            for n in 0..width {
                bytes.push(98);
                bytes.extend_from_slice(&(n as i32).to_be_bytes());
                bytes.extend_from_slice(&[97, (n % 31) as u8]);
            }
        }
        "deep" => {
            assert!(width > 0 && width <= 20000);
            for _ in 0..width {
                bytes.extend_from_slice(&[104, 1]);
            }
            bytes.extend_from_slice(&[97, 7]);
        }
        "small" | "suffix" => {
            assert_eq!(width, 1);
            bytes.extend_from_slice(&[97, 7]);
        }
        _ => panic!("unknown NIF decoder workload"),
    }
    let expected_used = bytes.len();
    if shape == "suffix" {
        bytes.extend([255; 65536]);
    }
    let atoms = dreamvm_atom_table::AtomTable::default();
    let domain = VmIdentityDomain::new();
    {
        let (document, used) =
            decode_nif_external_term_selected(&bytes, safe, &atoms, None, &domain).unwrap();
        assert_eq!(used, expected_used);
        match shape {
            "binary" => {
                let payload = document.binary_bytes().unwrap();
                assert_eq!(payload.len(), width);
                assert!(payload.iter().all(|byte| *byte == 0x5a));
            }
            "tuple" | "map" => {
                let NifCallTermDocument::Bounded { document, node } = document.as_ref() else {
                    panic!("expected a selected document");
                };
                let mut ordinal = 0;
                document.for_each_child(*node, |child| {
                    let expected = if shape == "tuple" {
                        ordinal % 31
                    } else if ordinal % 2 == 0 {
                        ordinal / 2
                    } else {
                        (ordinal / 2) % 31
                    };
                    assert_small(document, child, expected as i64);
                    ordinal += 1;
                });
                assert_eq!(ordinal, width * if shape == "map" { 2 } else { 1 });
            }
            "deep" => {
                let NifCallTermDocument::Bounded { document, node } = document.as_ref() else {
                    panic!("expected a selected document");
                };
                let mut child = *node;
                for _ in 0..width {
                    assert!(matches!(
                        document.kind(child),
                        Some(NifLoadTermNodeKind::Tuple { arity: 1 })
                    ));
                    child = document.first_child(child).unwrap();
                }
                assert_small(document, child, 7);
            }
            _ => {
                let NifCallTermDocument::Bounded { document, node } = document.as_ref() else {
                    panic!("expected a selected document");
                };
                assert_eq!(document.kind(*node), Some(&NifLoadTermNodeKind::Small(7)));
            }
        }
    }
    let mut digest = 0usize;
    for _ in 0..iterations {
        let (document, used) =
            decode_nif_external_term_selected(black_box(&bytes), safe, &atoms, None, &domain)
                .unwrap();
        digest = digest.wrapping_add(black_box(used));
        black_box(document);
    }
    println!("case={case} iterations={iterations} work_digest={digest}");
}
