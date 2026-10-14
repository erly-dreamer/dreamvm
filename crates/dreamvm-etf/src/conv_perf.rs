//! Real immutable-owner conversion workloads, with source building outside loops.
use std::{convert::Infallible, hint::black_box};

use dreamvm_gc::ProcessHeap;
use dreamvm_term::{
    FragmentBigIntSign, OwnedTermVisitEvent, OwnedTermVisitor, PreparedTermBuildPlan,
    VmIdentityDomain, VmIdentityRuntimeOwner,
};
use num_bigint::{BigInt, Sign};

use super::{OwnedEtfFrame, OwnedEtfValue, OwnedEtfVisitor, owned_to_etf};

#[test]
fn magnitude_conversion_preserves_zero_sign_and_partial_high_limbs() {
    for limbs in [
        vec![],
        vec![0],
        vec![0, 0],
        vec![1],
        vec![u64::MAX],
        vec![0, 1],
        vec![1, 0],
    ] {
        for (sign, arithmetic_sign) in [
            (FragmentBigIntSign::Positive, Sign::Plus),
            (FragmentBigIntSign::Negative, Sign::Minus),
        ] {
            let digits: Vec<u32> = limbs
                .iter()
                .flat_map(|limb: &u64| [*limb as u32, (*limb >> 32) as u32])
                .collect();
            let expected = super::bigint_to_etf(&BigInt::new(arithmetic_sign, digits));
            let actual = OwnedEtfVisitor::leaf(OwnedTermVisitEvent::BigInt {
                sign,
                limbs: limbs.clone().into_boxed_slice(),
            })
            .unwrap();
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn cons_stream_requires_exactly_two_children() {
    for children in 0..=3 {
        let mut visitor = OwnedEtfVisitor::default();
        visitor.visit(OwnedTermVisitEvent::BeginCons).unwrap();
        let mut rejected = false;
        for child in 0..children {
            if visitor.visit(OwnedTermVisitEvent::Small(child)).is_err() {
                rejected = true;
                break;
            }
        }
        if children != 2 {
            assert!(rejected || visitor.visit(OwnedTermVisitEvent::End).is_err());
        } else {
            visitor.visit(OwnedTermVisitEvent::End).unwrap();
            assert_eq!(
                visitor.finish().unwrap(),
                erly_etf::Term::List {
                    elements: vec![erly_etf::Term::SmallInteger(0)],
                    tail: Box::new(erly_etf::Term::SmallInteger(1)),
                }
            );
        }
    }
}

#[test]
fn nested_cons_requires_its_own_two_children() {
    let mut visitor = OwnedEtfVisitor::default();
    visitor.visit(OwnedTermVisitEvent::BeginCons).unwrap();
    visitor.visit(OwnedTermVisitEvent::Small(7)).unwrap();
    visitor.visit(OwnedTermVisitEvent::BeginCons).unwrap();
    visitor.visit(OwnedTermVisitEvent::Small(8)).unwrap();
    // The two staged values belong to different cons cells. The incomplete
    // child must not consume its parent's head as its missing tail.
    assert!(visitor.visit(OwnedTermVisitEvent::End).is_err());
    assert!(visitor.finish().is_err());
}

#[test]
#[ignore = "fixed-work conversion driver; run explicitly under pinned perf stat"]
fn owned_conversion() {
    let case = std::env::var("DREAM_ETF_CONV_CASE").expect("name a conversion workload");
    let iterations: usize = std::env::var("DREAM_ETF_PERF_ITERS")
        .unwrap_or_else(|_| "10000".to_owned())
        .parse()
        .unwrap();
    assert!(iterations > 0);
    let mut parts = case.split('-');
    let shape = parts.next().unwrap();
    let width: usize = parts.next().unwrap().parse().unwrap();
    assert!(width > 0 && width <= 4096);
    let negative_or_improper = parts.next() == Some("negative");
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut expected = erly_etf::Term::Nil;
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = match shape {
            "bigint" => {
                let mut limbs = vec![0x8123456789abcdefu64; width];
                *limbs.last_mut().unwrap() = 0x8000000000000001;
                let digits = limbs
                    .iter()
                    .flat_map(|limb| [*limb as u32, (*limb >> 32) as u32])
                    .collect();
                expected = super::bigint_to_etf(&BigInt::new(
                    if negative_or_improper {
                        Sign::Minus
                    } else {
                        Sign::Plus
                    },
                    digits,
                ));
                builder.integer_from_magnitude(negative_or_improper, &limbs)?
            }
            "list" | "listheads" | "listcompound" => {
                let (mut tail, expected_tail) = if shape == "listcompound" {
                    let first = builder.small(7)?;
                    let second = builder.small(8)?;
                    (
                        builder.tuple(&[first, second])?,
                        erly_etf::Term::Tuple(vec![
                            erly_etf::Term::SmallInteger(7),
                            erly_etf::Term::SmallInteger(8),
                        ]),
                    )
                } else if negative_or_improper {
                    (builder.small(7)?, erly_etf::Term::SmallInteger(7))
                } else {
                    (builder.nil()?, erly_etf::Term::Nil)
                };
                let mut expected_elements = Vec::new();
                for index in (0..width).rev() {
                    let first = (index % 31) as i64;
                    let mut head = builder.small(first)?;
                    let mut expected_head = erly_etf::Term::SmallInteger(first as u8);
                    if shape == "listheads" {
                        let second = builder.small((first + 1) % 31)?;
                        let nil = builder.nil()?;
                        let inner_tail = builder.cons(second, nil)?;
                        head = builder.cons(head, inner_tail)?;
                        expected_head = erly_etf::Term::List {
                            elements: vec![
                                expected_head,
                                erly_etf::Term::SmallInteger(((first + 1) % 31) as u8),
                            ],
                            tail: Box::new(erly_etf::Term::Nil),
                        };
                    }
                    tail = builder.cons(head, tail)?;
                    expected_elements.push(expected_head);
                }
                expected_elements.reverse();
                expected = erly_etf::Term::List {
                    elements: expected_elements,
                    tail: Box::new(expected_tail),
                };
                tail
            }
            "tuplemixed" => {
                let mut fields = Vec::new();
                let mut expected_fields = Vec::new();
                for index in 0..width {
                    if index % 2 == 0 {
                        fields.push(builder.small((index % 31) as i64)?);
                        expected_fields.push(erly_etf::Term::SmallInteger((index % 31) as u8));
                    } else {
                        let mut tail = builder.nil()?;
                        for n in (0..4).rev() {
                            let head = builder.small(n)?;
                            tail = builder.cons(head, tail)?;
                        }
                        fields.push(tail);
                        expected_fields.push(erly_etf::Term::List {
                            elements: (0..4).map(erly_etf::Term::SmallInteger).collect(),
                            tail: Box::new(erly_etf::Term::Nil),
                        });
                    }
                }
                expected = erly_etf::Term::Tuple(expected_fields);
                builder.tuple(&fields)?
            }
            "maplists" => {
                assert!(width <= 64);
                let mut pairs = Vec::new();
                let mut expected_pairs = Vec::new();
                for index in 0..width {
                    let key = builder.small(index as i64)?;
                    let mut tail = builder.nil()?;
                    for n in (0..2).rev() {
                        let head = builder.small(n)?;
                        tail = builder.cons(head, tail)?;
                    }
                    pairs.push((key, tail));
                    expected_pairs.push((
                        erly_etf::Term::SmallInteger(index as u8),
                        erly_etf::Term::List {
                            elements: vec![
                                erly_etf::Term::SmallInteger(0),
                                erly_etf::Term::SmallInteger(1),
                            ],
                            tail: Box::new(erly_etf::Term::Nil),
                        },
                    ));
                }
                expected = erly_etf::Term::Map(expected_pairs);
                builder.canonical_map(
                    &pairs,
                    dreamvm_term::CanonicalMapBuildBudget::new(64, 65536, 67108864, 1048576),
                )?
            }
            "tuple" => {
                let fields = (0..width)
                    .map(|index| builder.small((index % 31) as i64))
                    .collect::<Result<Vec<_>, _>>()?;
                expected = erly_etf::Term::Tuple(
                    (0..width)
                        .map(|index| erly_etf::Term::SmallInteger((index % 31) as u8))
                        .collect(),
                );
                builder.tuple(&fields)?
            }
            "deep" => {
                let mut value = builder.small(7)?;
                expected = erly_etf::Term::SmallInteger(7);
                for _ in 0..width {
                    value = builder.tuple(&[value])?;
                    let child = std::mem::replace(&mut expected, erly_etf::Term::Nil);
                    expected = erly_etf::Term::Tuple(vec![child]);
                }
                value
            }
            "small" => {
                expected = erly_etf::Term::SmallInteger(7);
                builder.small(7)?
            }
            _ => panic!("unknown conversion workload"),
        };
        builder.select_result(value)
    })
    .unwrap();
    let (source, incident) =
        ProcessHeap::build_off_vm_owned_plan(&lease, plan, |_| -> Result<_, Infallible> {
            unreachable!("numeric workloads admit no atoms")
        })
        .unwrap();
    assert!(!incident);
    assert_eq!(owned_to_etf(source.clone()).unwrap(), expected);
    let expected_width = erly_etf::encode_with_prefix(&expected).len();
    let mut digest = 0usize;
    for _ in 0..iterations {
        let result = owned_to_etf(black_box(source.clone())).unwrap();
        black_box(result);
        digest = digest.wrapping_add(expected_width);
    }
    println!(
        "case={case} iterations={iterations} frame_bytes={} value_bytes={} work_digest={digest}",
        std::mem::size_of::<OwnedEtfFrame>(),
        std::mem::size_of::<OwnedEtfValue>()
    );
}
