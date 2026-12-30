use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use firesend_desktop::ssh::shell_quote_posix;
use sha2::{Digest, Sha256};

fn bench_shell_quoting(c: &mut Criterion) {
    let mut group = c.benchmark_group("shell_quote_posix");

    let short_path = "/var/log/app.log";
    let complex_path = "/home/user/my folder (2026)/special 'quotes' & $variables; test.bin";
    let adversarial_path = "/home/victim/folder/$(reboot && rm -rf --no-preserve-root /)/`cat /etc/shadow`/'\"test\"'/file.dat";

    group.bench_function("short_path", |b| {
        b.iter(|| shell_quote_posix(black_box(short_path)))
    });

    group.bench_function("complex_path", |b| {
        b.iter(|| shell_quote_posix(black_box(complex_path)))
    });

    group.bench_function("adversarial_path", |b| {
        b.iter(|| shell_quote_posix(black_box(adversarial_path)))
    });

    group.finish();
}

fn bench_sha256_hashing(c: &mut Criterion) {
    let mut group = c.benchmark_group("sha256_integrity");

    for size in [64 * 1024, 256 * 1024, 1024 * 1024] {
        let buffer = vec![0x5au8; size];
        group.throughput(Throughput::Bytes(size as u64));
        group.bench_with_input(BenchmarkId::from_parameter(format!("{size}B")), &buffer, |b, buf| {
            b.iter(|| {
                let mut hasher = Sha256::new();
                hasher.update(black_box(buf));
                let _res = hasher.finalize();
            })
        });
    }

    group.finish();
}

fn bench_buffer_chunking(c: &mut Criterion) {
    let mut group = c.benchmark_group("buffer_copy");
    let total_size = 16 * 1024 * 1024;
    let source = vec![0x42u8; total_size];

    group.throughput(Throughput::Bytes(total_size as u64));
    group.bench_function("16MB_chunked_256KB", |b| {
        b.iter(|| {
            let mut total_copied = 0;
            let mut dest = vec![0u8; 256 * 1024];
            for chunk in source.chunks(256 * 1024) {
                dest[..chunk.len()].copy_from_slice(chunk);
                total_copied += black_box(chunk.len());
            }
            total_copied
        })
    });

    group.finish();
}

criterion_group!(benches, bench_shell_quoting, bench_sha256_hashing, bench_buffer_chunking);
criterion_main!(benches);
