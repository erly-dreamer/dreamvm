use rustler::thread::{spawn, JobSpawner, ThreadSpawner};

fn main() {
    let _ = spawn::<ThreadSpawner, _>;
    fn accepts_spawner<S: JobSpawner>() {}
    accepts_spawner::<ThreadSpawner>();
}
