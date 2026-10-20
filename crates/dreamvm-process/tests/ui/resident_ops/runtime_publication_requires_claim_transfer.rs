use dreamvm_process::RuntimePidPublication;

fn publish_without_claim(publication: &mut RuntimePidPublication) {
    let _ = publication.try_publish();
    let _ = publication.try_publish_if(&mut || true);
    let _ = publication.try_publish_with(&mut || {});
    let _ = publication.take_published_generation_claim();
}

fn main() {}
