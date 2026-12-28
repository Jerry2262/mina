//! 本地存档读写：原子写入 + 损坏容错回退。
//! 纯 Rust 实现，不依赖安卓 API；目录由上层（src/platform）传入。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::core::{is_valid_cell_value, GameState, Rng};

const SAVE_FILE_NAME: &str = "mina_save_v1.json";
const TMP_FILE_NAME: &str = "mina_save_v1.json.tmp";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct SaveFile {
    #[serde(default = "default_version")]
    version: u32,
    board: Vec<u32>,
    score: u64,
    #[serde(default)]
    best_score: u64,
}

fn default_version() -> u32 {
    1
}

fn save_path(dir: &Path) -> PathBuf {
    dir.join(SAVE_FILE_NAME)
}

/// 将当前棋局与最高分写入本地 JSON（先写临时文件再原子重命名，防止写到一半被杀导致文件损坏）。
pub fn save(dir: &Path, state: &GameState) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let payload = SaveFile {
        version: 1,
        board: state.board.to_vec(),
        score: state.score,
        best_score: state.best_score,
    };
    let text = serde_json::to_string(&payload).map_err(io::Error::other)?;
    let tmp = dir.join(TMP_FILE_NAME);
    fs::write(&tmp, text)?;
    fs::rename(&tmp, save_path(dir))?;
    Ok(())
}

/// 读取存档恢复游戏；无存档或存档损坏时返回新开局并尽量保留最高分，且立刻回写一份干净存档。
pub fn load_or_new(dir: &Path, rng: &mut Rng) -> GameState {
    let _ = fs::create_dir_all(dir);
    let path = save_path(dir);
    let raw = fs::read_to_string(&path).ok();

    if let Some(text) = raw {
        if let Ok(data) = serde_json::from_str::<SaveFile>(&text) {
            let best = data.best_score.max(data.score);
            if data.board.len() == 16 && data.board.iter().copied().all(is_valid_cell_value) {
                let mut board = [0u32; 16];
                board.copy_from_slice(&data.board);
                return GameState::from_board(board, data.score, best);
            }
            // 棋盘数据非法但解析出了最高分：保留最高分，开新局并覆盖干净存档
            let fresh = GameState::new(best, rng);
            let _ = save(dir, &fresh);
            return fresh;
        }

        // JSON 语法损坏：尽力抢救 best_score 字段
        let salvaged_best = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| {
                let b = v.get("best_score").and_then(|x| x.as_u64()).unwrap_or(0);
                let s = v.get("score").and_then(|x| x.as_u64()).unwrap_or(0);
                Some(b.max(s))
            })
            .unwrap_or(0);
        let fresh = GameState::new(salvaged_best, rng);
        let _ = save(dir, &fresh);
        return fresh;
    }

    let fresh = GameState::new(0, rng);
    let _ = save(dir, &fresh);
    fresh
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("mina-test-{}-{}", std::process::id(), n));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn save_and_reload_roundtrip() {
        let dir = TempDir::new();
        let mut rng = Rng::new(77);
        let mut s = GameState::new(0, &mut rng);
        s.apply_move(crate::core::Direction::Left, &mut rng);
        save(&dir.0, &s).unwrap();

        let mut rng2 = Rng::new(888);
        let loaded = load_or_new(&dir.0, &mut rng2);
        assert_eq!(loaded, s);
    }

    #[test]
    fn missing_file_creates_valid_new_game_and_persists_it() {
        let dir = TempDir::new();
        let mut rng = Rng::new(1);
        let s = load_or_new(&dir.0, &mut rng);
        assert_eq!(s.board.iter().filter(|&&v| v != 0).count(), 2);
        assert!(dir.0.join(SAVE_FILE_NAME).exists());
    }

    #[test]
    fn corrupt_json_falls_back_without_panicking_and_recovers() {
        let dir = TempDir::new();
        fs::write(save_path(&dir.0), "{ not valid json !!!").unwrap();
        let mut rng = Rng::new(2);
        let s = load_or_new(&dir.0, &mut rng);
        assert_eq!(s.board.iter().filter(|&&v| v != 0).count(), 2);
        assert_eq!(s.best_score, 0);

        // 再读一次已修复的存档应正常
        let s2 = load_or_new(&dir.0, &mut rng);
        assert_eq!(s2, s);
    }

    #[test]
    fn invalid_board_values_preserve_best_score() {
        let dir = TempDir::new();
        // 棋盘里有非 2 的幂非法值 7，长度也不足 16，但 best_score=456 可读
        fs::write(
            save_path(&dir.0),
            r#"{"version":1,"board":[3,7],"score":10,"best_score":456}"#,
        )
        .unwrap();
        let mut rng = Rng::new(3);
        let s = load_or_new(&dir.0, &mut rng);
        assert_eq!(s.score, 0);
        assert_eq!(s.best_score, 456);
        assert_eq!(s.board.iter().filter(|&&v| v != 0).count(), 2);
    }

    #[test]
    fn game_over_saved_state_is_restored_as_game_over() {
        let dir = TempDir::new();
        let mut board = [0u32; 16];
        for r in 0..4 {
            for c in 0..4 {
                board[r * 4 + c] = if (r + c) % 2 == 0 { 2 } else { 4 };
            }
        }
        let s = GameState::from_board(board, 999, 1000);
        assert!(s.game_over);
        save(&dir.0, &s).unwrap();

        let mut rng = Rng::new(9);
        let loaded = load_or_new(&dir.0, &mut rng);
        assert_eq!(loaded, s);
        assert!(loaded.game_over);
    }

    #[test]
    fn full_integration_play_save_kill_reload_loop() {
        let dir = TempDir::new();
        let mut rng = Rng::new(20261228);
        let mut live = GameState::new(0, &mut rng);
        let dirs = [
            crate::core::Direction::Up,
            crate::core::Direction::Right,
            crate::core::Direction::Down,
            crate::core::Direction::Left,
        ];
        for i in 0..80 {
            live.apply_move(dirs[i % 4], &mut rng);
            save(&dir.0, &live).unwrap();
            if live.game_over {
                let best = live.best_score;
                live = GameState::new(best, &mut rng);
            }
            // 每步模拟重进进程读一次，必须与内存状态完全一致
            let mut other_rng = Rng::new(i as u64 + 1);
            let restored = load_or_new(&dir.0, &mut other_rng);
            assert_eq!(restored, live, "mismatch after step {i}");
        }
    }
}
