//! 想起（UserPromptSubmit の読み取り）用の、プロセス間の同時 API 数の制限と再試行の補助。
//!
//! 背景: 本番の Worker は D1 を使い、重い検索（/v4/search）が D1 で実質直列に処理される。複数のセッションが
//! 同時にフックを起動すると D1 の待ち行列が溢れ、`503 Memory database is temporarily overloaded`
//! （Retry-After: 10）が返って想起が空になる。サーバーの処理能力は変えられないため、クライアント側で
//! 「同時に API へ出す読み取り数」をプロセスをまたいで絞り、一時エラーは締切内で短く再試行する。
//!
//! 仕組み: 状態フォルダー配下のスロットファイルに対する OS のアドバイザリロック（`File::try_lock`）を
//! 数個のスロットとして使う。プロセスが異常終了してもロックは OS が解放するため、残骸で詰まらない。
//! ロックの準備に失敗した場合（読み取り専用の環境など）は制限なしで進める（フェイルオープン）。
use std::{fs::TryLockError, io::ErrorKind};
use std::{
    fs::{self, File, OpenOptions},
    path::Path,
    thread,
    time::{Duration, Instant},
};

/// プロセス間で同時に API へ出す想起の読み取り数。D1 は重い検索を直列に処理するため、
/// 増やしても処理量は増えず、待ち行列の溢れ（過負荷）だけを招く。2 は単独セッションの
/// topic と recent の並列（従来どおり）を妨げない最小値。
pub const SLOTS: usize = 2;
/// 1 回の試行に最低限残しておきたい時間。これを切る残り時間では新しい試行を始めない。
pub const MIN_ATTEMPT_MS: u64 = 1200;
/// 一時エラー（429/502/503/504）を含む最大試行回数（最初の1回を含む）。
pub const MAX_ATTEMPTS: u32 = 3;
const POLL: Duration = Duration::from_millis(25);

/// 取得したスロット。破棄（ファイルを閉じる）でロックが解放される。
pub struct Permit {
    _file: File,
}

/// 0..bound の擬似乱数。暗号用途ではなく、待ち時間のばらつき（ジッター）用。
pub fn jitter(bound: u64) -> u64 {
    if bound == 0 {
        return 0;
    }
    let bytes = uuid::Uuid::new_v4().as_u128();
    (bytes % bound as u128) as u64
}

/// `dir` のスロットファイルを `give_up_at` まで待って1つ取得する。取得できなければ `Err(())`。
/// `dir` を準備できない場合は、制限できないので待たずに `Ok(None)`（フェイルオープン）。
pub fn acquire(dir: &Path, slots: usize, give_up_at: Instant) -> Result<Option<Permit>, ()> {
    if fs::create_dir_all(dir).is_err() {
        return Ok(None);
    }
    let files: Vec<Option<File>> = (0..slots.max(1))
        .map(|n| {
            OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.join(format!("recall-api-{n}.lock")))
                .ok()
        })
        .collect();
    let start = jitter(files.len() as u64) as usize;
    let file = lock_slot(files, start, give_up_at, File::try_lock)?;
    Ok(file.map(|file| Permit { _file: file }))
}

fn lock_slot<T>(
    mut slots: Vec<Option<T>>,
    start: usize,
    give_up_at: Instant,
    try_lock: impl Fn(&T) -> Result<(), TryLockError>,
) -> Result<Option<T>, ()> {
    loop {
        for offset in 0..slots.len() {
            let index = (start + offset) % slots.len();
            let Some(slot) = &slots[index] else {
                continue;
            };
            match try_lock(slot) {
                Ok(()) => return Ok(slots[index].take()),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(error)) if error.kind() == ErrorKind::Interrupted => {}
                Err(TryLockError::Error(_)) => slots[index] = None,
            }
        }
        if slots.iter().all(Option::is_none) {
            return Ok(None);
        }
        if Instant::now() >= give_up_at {
            return Err(());
        }
        thread::sleep(POLL + Duration::from_millis(jitter(20)));
    }
}

/// 429/502/503/504 は一時的な過負荷・中継の失敗として再試行の対象にする。
pub fn retryable_status(status: Option<u16>) -> bool {
    matches!(status, Some(429 | 502 | 503 | 504))
}

/// 再試行までの待ち時間（ミリ秒）を決める。`remaining_ms` は締切までの残り。
/// 待った後に最低 MIN_ATTEMPT_MS が残らないなら `None`（これ以上は再試行しない）。
///
/// サーバーの Retry-After は尊重する（収まるなら必ずその時間だけ待つ）。ただし D1 過負荷の Retry-After は
/// 固定値の 10 秒で、フックの締切（約 9 秒）に収まらない。収まらない場合は待ち切れないので、
/// 指数バックオフ（600ms, 1200ms … + 最大 300ms のジッター）の短い間隔で試す。試行回数は MAX_ATTEMPTS までなので、
/// 過負荷のサーバーへ連打することはない。
pub fn retry_delay(attempt: u32, retry_after_ms: Option<u64>, remaining_ms: u64) -> Option<u64> {
    let budget = remaining_ms.checked_sub(MIN_ATTEMPT_MS)?;
    let delay = match retry_after_ms {
        Some(ms) if ms <= budget => ms + jitter(100),
        _ => 600u64 * (1 << attempt.min(4)) + jitter(300),
    };
    (delay <= budget).then_some(delay)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn discard(dir: &std::path::Path) {
        if std::env::var("REMNIFOLD_KEEP_TEST_STATE").as_deref() != Ok("1") {
            let _ = fs::remove_dir_all(dir);
        }
    }

    fn dir() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("remnifold-throttle-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn slots_are_exclusive_and_released_on_drop() {
        let dir = dir();
        let soon = || Instant::now() + Duration::from_millis(80);
        let a = acquire(&dir, 2, soon()).unwrap().unwrap();
        let b = acquire(&dir, 2, soon()).unwrap().unwrap();
        assert!(acquire(&dir, 2, soon()).is_err());
        drop(a);
        let c = acquire(&dir, 2, soon()).unwrap().unwrap();
        drop((b, c));
        discard(&dir);
    }

    #[test]
    fn unusable_directory_fails_open() {
        let file =
            std::env::temp_dir().join(format!("remnifold-throttle-file-{}", uuid::Uuid::new_v4()));
        fs::write(&file, b"x").unwrap();
        assert!(matches!(
            acquire(&file.join("sub"), 2, Instant::now()),
            Ok(None)
        ));
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn a_retry_after_that_does_not_fit_falls_back_to_a_short_backoff() {
        let d = retry_delay(0, Some(10_000), 8000).unwrap();
        assert!((600..900).contains(&d));
    }

    #[test]
    fn the_backoff_grows_with_each_attempt() {
        let d = retry_delay(1, None, 8000).unwrap();
        assert!((1200..1500).contains(&d));
    }

    #[test]
    fn no_retry_when_too_little_time_remains_after_waiting() {
        assert!(retry_delay(0, None, 1500).is_none());
    }

    mod acquire {
        use super::*;

        fn soon() -> Instant {
            Instant::now() + Duration::from_millis(60)
        }

        #[test]
        fn zero_slots_behave_as_one() {
            let dir = dir();
            let held = acquire(&dir, 0, soon()).unwrap().unwrap();
            assert!(acquire(&dir, 0, soon()).is_err());
            drop(held);
            discard(&dir);
        }

        #[test]
        fn one_lock_file_per_slot() {
            let dir = dir();
            let held = acquire(&dir, 3, soon()).unwrap().unwrap();
            let mut names: Vec<String> = fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            assert_eq!(
                names,
                [
                    "recall-api-0.lock",
                    "recall-api-1.lock",
                    "recall-api-2.lock"
                ]
            );
            drop(held);
            discard(&dir);
        }

        #[test]
        fn a_free_slot_is_taken_even_when_the_deadline_has_passed() {
            let dir = dir();
            let held = acquire(&dir, 1, Instant::now()).unwrap();
            assert!(held.is_some());
            drop(held);
            discard(&dir);
        }

        #[test]
        fn a_busy_slot_gives_up_at_a_passed_deadline() {
            let dir = dir();
            let held = acquire(&dir, 1, soon()).unwrap().unwrap();
            assert!(acquire(&dir, 1, Instant::now()).is_err());
            drop(held);
            discard(&dir);
        }

        #[test]
        fn a_slot_freed_while_waiting_is_taken() {
            let dir = dir();
            let held = acquire(&dir, 1, soon()).unwrap().unwrap();
            let releaser = thread::spawn(move || {
                thread::sleep(Duration::from_millis(60));
                drop(held);
            });
            let taken = acquire(&dir, 1, Instant::now() + Duration::from_secs(5)).unwrap();
            assert!(taken.is_some());
            releaser.join().unwrap();
            drop(taken);
            discard(&dir);
        }
    }

    #[test]
    fn only_transient_statuses_are_retried() {
        let cases = [
            (Some(429), true),
            (Some(502), true),
            (Some(503), true),
            (Some(504), true),
            (None, false),
            (Some(400), false),
            (Some(401), false),
            (Some(404), false),
            (Some(500), false),
        ];
        for (status, expected) in cases {
            assert_eq!(retryable_status(status), expected, "{status:?}");
        }
    }

    #[test]
    fn a_slot_that_cannot_be_locked_is_dropped_instead_of_waited_for() {
        let unsupported = |_: &u8| Err(TryLockError::Error(ErrorKind::Unsupported.into()));
        let later = Instant::now() + Duration::from_secs(5);
        assert_eq!(
            lock_slot(vec![Some(0), Some(1)], 0, later, unsupported),
            Ok(None)
        );
        for busy in [
            || TryLockError::WouldBlock,
            || TryLockError::Error(ErrorKind::Interrupted.into()),
        ] {
            assert_eq!(
                lock_slot(vec![Some(0)], 0, Instant::now(), |_| Err(busy())),
                Err(())
            );
        }
    }
}
