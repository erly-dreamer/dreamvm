//! Real HTTP plan preparation with live partial charlist roots.
use super::*;
use crate::Resource;
use dreamvm_gc::{ProcessHeap, Rootset};
use dreamvm_term::{
    SchedulerTermLease, TermBuildRootMap, VmIdentityDomain, VmIdentityRuntimeOwner,
};
use std::convert::Infallible;
use std::hint::black_box;
use std::sync::Barrier;

fn parsed(case: &str) -> HttpParsed {
    let version = HttpVersion { major: 1, minor: 1 };
    match case {
        "zero" => HttpParsed::Eoh,
        "get" => HttpParsed::Request {
            method: Ok("GET"),
            uri: HttpUri::AbsPath(b"/index".to_vec()),
            version,
        },
        "star" => HttpParsed::Request {
            method: Ok("OPTIONS"),
            uri: HttpUri::Star,
            version,
        },
        "bare" => HttpParsed::Request {
            method: Ok("GET"),
            uri: HttpUri::String(b"index".to_vec()),
            version,
        },
        "empty" => HttpParsed::Response {
            version,
            status: 200,
            phrase: Vec::new(),
        },
        "one" => HttpParsed::Error(b"bad line".to_vec()),
        "two" => HttpParsed::Request {
            method: Ok("GET"),
            uri: HttpUri::AbsoluteUri {
                https: false,
                host: b"example.org".to_vec(),
                port: Some(8080),
                path: b"/index".to_vec(),
            },
            version,
        },
        "three" | "long" | "slice256" | "slice257" | "slice300" | "slice512" => {
            HttpParsed::Header {
                field: Err(b"X-Dream".to_vec()),
                reserved: b"X-Dream".to_vec(),
                value: (0..match case {
                    "long" => 1300,
                    "slice256" => 256,
                    "slice257" => 257,
                    "slice300" => 300,
                    "slice512" => 512,
                    _ => 11,
                })
                    .map(|i| b'a' + (i % 23) as u8)
                    .collect(),
            }
        }
        "request" => HttpParsed::Request {
            method: Err(b"DREAM".to_vec()),
            uri: HttpUri::Scheme {
                scheme: b"ftp".to_vec(),
                rest: b"//host/path".to_vec(),
            },
            version,
        },
        "response" => HttpParsed::Response {
            version,
            status: 200,
            phrase: b"OK".to_vec(),
        },
        "header" => HttpParsed::Header {
            field: Ok((1, "content-length")),
            reserved: b"Content-Length".to_vec(),
            value: b"42".to_vec(),
        },
        _ => panic!("unknown HTTP case"),
    }
}

fn publish(
    plan: PreparedTermBuildPlan,
    mut roots: Vec<ExecutionWord>,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
) -> (ExecutionWord, Vec<ExecutionWord>) {
    let map = TermBuildRootMap::from_complete_inventory_ordinals(
        roots.len(),
        (0..roots.len()).collect::<Vec<_>>().into_boxed_slice(),
    )
    .unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    map,
                    |atom| Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
                    |admission| {
                        let mut inventory = Rootset::with_capacity(roots.len());
                        for root in &mut roots {
                            admission.admit(*root)?;
                            inventory.push(root);
                        }
                        Ok::<_, dreamvm_term::RegionRootValidationRejection>(inventory)
                    },
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let (publication, _, _, incident) = commit.into_parts();
    assert!(!incident);
    let mut word = dreamvm_term::execution_word_proof().nil();
    publication.publish_into(&mut word);
    (word, roots)
}

fn final_builder(
    parsed: HttpParsed,
    socket: SocketIdentity,
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
) -> SelectedDeferredHttpMessageBuilder {
    let mut builder = SelectedDeferredHttpMessageBuilder::try_new(
        parsed,
        socket,
        SocketKind::Tcp,
        true,
        dreamvm_term::execution_word_proof().nil(),
    )
    .unwrap_or_else(|_| panic!("HTTP fixture builder admission"));
    loop {
        let (plan, local, _, disposition) = builder.prepare_selected().unwrap().into_parts();
        if matches!(
            disposition,
            DeferredMessageBuildDisposition::Complete { .. }
        ) {
            break;
        }
        let all: Vec<_> = builder
            .execution_word_roots_mut()
            .map(|word| *word)
            .collect();
        let roots = local.iter().map(|index| all[*index]).collect();
        let (word, roots) = publish(plan, roots, heap, lease);
        for (slot, updated) in builder.execution_word_roots_mut().zip(roots) {
            *slot = updated;
        }
        *builder.selected_partial_root_mut().unwrap() = word;
        builder.commit_selected_yield();
    }
    builder
}

fn fingerprint(
    term: dreamvm_term::RegionSetTermRef<'_>,
    output: &mut Vec<u8>,
    fields: &mut Vec<Vec<u8>>,
) {
    if let Some(atom) = term.as_atom().unwrap() {
        output.push(b'a');
        output.extend_from_slice(&atom.as_str().len().to_le_bytes());
        output.extend_from_slice(atom.as_str().as_bytes());
    } else if let Some(small) = term.as_small() {
        output.push(b'i');
        output.extend_from_slice(&small.to_le_bytes());
    } else if let Some(bytes) = term.as_binary_bytes().unwrap() {
        output.push(b'b');
        output.extend_from_slice(&bytes.len().to_le_bytes());
        output.extend_from_slice(&bytes);
        fields.push(bytes);
    } else if let Some(arity) = term.tuple_arity().unwrap() {
        output.push(b't');
        output.extend_from_slice(&arity.to_le_bytes());
        for index in 0..arity {
            term.with_tuple_element(index, |field| fingerprint(field, output, fields))
                .unwrap()
                .unwrap();
        }
    } else if term.as_resource_ref().unwrap().is_some() {
        output.push(b'r');
    } else {
        let mut bytes = Vec::new();
        let visit = term
            .visit_list(10000, |item| {
                match item {
                    dreamvm_term::RegionSetListItem::Element(head) => {
                        bytes.push(u8::try_from(head.as_small().unwrap()).unwrap())
                    }
                    dreamvm_term::RegionSetListItem::ImproperTail(_) => {
                        panic!("HTTP fields must be proper lists")
                    }
                }
                true
            })
            .unwrap();
        assert!(
            matches!(visit, dreamvm_term::RegionSetListVisit::Proper { .. }),
            "{visit:?}"
        );
        output.push(b'l');
        output.extend_from_slice(&bytes.len().to_le_bytes());
        output.extend_from_slice(&bytes);
        fields.push(bytes);
    }
}

fn run_owner(mode: &str, case: &str, iterations: usize, barrier: &Barrier) -> u64 {
    let domain = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(domain);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let resource = Resource::new_unregistered(());
    let socket: SocketIdentity = resource.as_resource_ref().into();
    let input = parsed(case);
    let mut builder = (mode == "charlist")
        .then(|| final_builder(input.clone(), socket.clone(), &mut heap, &lease));
    let roots = if mode == "charlist" {
        let builder = builder.as_ref().unwrap();
        let mut roots = builder.built.clone();
        roots.extend(builder.current);
        roots
    } else {
        Vec::new()
    };
    let warm_plan = if mode == "binary" {
        prepare_selected_http_bin_message_plan(&input, &socket, SocketKind::Tcp).unwrap()
    } else {
        builder
            .as_ref()
            .unwrap()
            .prepare_selected()
            .unwrap()
            .into_parts()
            .0
    };
    let (word, roots) = publish(warm_plan, roots, &mut heap, &lease);
    if let Some(builder) = &mut builder {
        for (slot, updated) in builder.execution_word_roots_mut().zip(roots) {
            *slot = updated;
        }
    }
    let prepare = || match mode {
        "binary" => {
            prepare_selected_http_bin_message_plan(&input, &socket, SocketKind::Tcp).unwrap()
        }
        "charlist" => {
            let (plan, _, _, disposition) = builder
                .as_ref()
                .unwrap()
                .prepare_selected()
                .unwrap()
                .into_parts();
            assert!(matches!(
                disposition,
                DeferredMessageBuildDisposition::Complete { message_count: 2 }
            ));
            plan
        }
        _ => panic!("unknown HTTP mode"),
    };

    let mut bytes = Vec::new();
    let mut fields = Vec::new();
    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(word, |term| fingerprint(term, &mut bytes, &mut fields))
            .unwrap()
    });
    let expected: Vec<_> = (0..)
        .map_while(|index| string_field(&input, index).map(<[u8]>::to_vec))
        .collect();
    assert_eq!(fields, expected, "{mode} {case}: exact HTTP field bytes");
    let digest = bytes.into_iter().fold(0xcbf29ce484222325u64, |sum, byte| {
        (sum ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    barrier.wait();
    for _ in 0..iterations {
        drop(black_box(prepare()));
    }
    drop(builder);
    drop(socket);
    drop(heap);
    assert_eq!(resource.strong_count(), 1);
    assert!(!resource.is_closed());
    digest
}

#[test]
fn all_http_shapes_prepare_with_live_roots() {
    for mode in ["binary", "charlist"] {
        for case in [
            "zero", "one", "two", "three", "long", "request", "response", "header", "slice256",
            "slice257", "slice300", "slice512", "get", "star", "bare", "empty",
        ] {
            run_owner(mode, case, 1, &Barrier::new(1));
        }
    }
}

#[test]
#[ignore = "fixed-work HTTP plan scratch storage qualification"]
fn fixed_work() {
    let mode = std::env::var("DREAM_HTTP_MODE").unwrap();
    let case = std::env::var("DREAM_HTTP_CASE").unwrap();
    let iterations: usize = std::env::var("DREAM_HTTP_ITERS").unwrap().parse().unwrap();
    let cpus: Vec<usize> = std::env::var("DREAM_HTTP_CPUS")
        .unwrap()
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    assert!(iterations > 0 && matches!(cpus.len(), 1 | 4));
    assert!(
        cpus.iter()
            .enumerate()
            .all(|(i, cpu)| !cpus[..i].contains(cpu))
    );
    let barrier = Barrier::new(cpus.len());
    let digests = std::thread::scope(|scope| {
        let jobs: Vec<_> = cpus
            .iter()
            .map(|&cpu| {
                let (mode, case, barrier) = (&mode, &case, &barrier);
                scope.spawn(move || {
                    assert!(cpu < rustix::thread::CpuSet::MAX_CPU);
                    let mut affinity = rustix::thread::CpuSet::new();
                    affinity.set(cpu);
                    rustix::thread::sched_setaffinity(None, &affinity).unwrap();
                    assert!(rustix::thread::sched_getaffinity(None).unwrap().is_set(cpu));
                    run_owner(mode, case, iterations, barrier)
                })
            })
            .collect();
        jobs.into_iter()
            .map(|job| job.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(digests.iter().all(|digest| *digest == digests[0]));
    println!("work_digest={}:{}", iterations * cpus.len(), digests[0]);
}
