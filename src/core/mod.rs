//! 2048 纯规则与状态机。
//! 不依赖任何 UI 框架或安卓运行时，可在 PC 上直接 `cargo test`。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GameState {
    pub board: [u32; 16],
    pub score: u64,
    pub best_score: u64,
    pub game_over: bool,
}

/// 无外部依赖的 SplitMix64 随机数生成器，支持注入种子保证测试确定性。
#[derive(Debug, Clone)]
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, bound: usize) -> usize {
        if bound == 0 {
            return 0;
        }
        (self.next_u64() % bound as u64) as usize
    }

    pub fn next_tile_value(&mut self) -> u32 {
        if self.below(10) == 0 {
            4
        } else {
            2
        }
    }
}

/// 判断单个格子值是否合法（0 或 >=2 的 2 的幂）。
pub fn is_valid_cell_value(v: u32) -> bool {
    v == 0 || (v >= 2 && v.is_power_of_two())
}

/// 棋盘 16 格是否已满且无任何水平或垂直相邻相等值。
pub fn is_board_over(board: &[u32; 16]) -> bool {
    for r in 0..4 {
        for c in 0..4 {
            let v = board[r * 4 + c];
            if v == 0 {
                return false;
            }
            if c + 1 < 4 && board[r * 4 + (c + 1)] == v {
                return false;
            }
            if r + 1 < 4 && board[(r + 1) * 4 + c] == v {
                return false;
            }
        }
    }
    true
}

/// 单条长度为 4 的线向“数组下标 0 方向”滑动合并。
/// 返回 (新线, 本次合并得分)。每个原方块每次移动最多合并一次。
pub fn slide_line(line: [u32; 4]) -> ([u32; 4], u64) {
    let nonzero: Vec<u32> = line.iter().copied().filter(|&v| v != 0).collect();
    let mut out = [0u32; 4];
    let mut out_idx = 0usize;
    let mut gained: u64 = 0;
    let mut i = 0usize;
    while i < nonzero.len() {
        if i + 1 < nonzero.len() && nonzero[i] == nonzero[i + 1] {
            let merged = nonzero[i] * 2;
            out[out_idx] = merged;
            gained += merged as u64;
            i += 2;
        } else {
            out[out_idx] = nonzero[i];
            i += 1;
        }
        out_idx += 1;
    }
    (out, gained)
}

/// 某方向某条线上 4 个格子下标，顺序为“先到达的边界格 -> 最后方格”。
fn line_indices(dir: Direction, line: usize) -> [usize; 4] {
    match dir {
        Direction::Left => [line * 4, line * 4 + 1, line * 4 + 2, line * 4 + 3],
        Direction::Right => [line * 4 + 3, line * 4 + 2, line * 4 + 1, line * 4],
        Direction::Up => [line, line + 4, line + 8, line + 12],
        Direction::Down => [line + 12, line + 8, line + 4, line],
    }
}

impl GameState {
    /// 开启新一局：清空棋盘，生成初始 2 个块，保留传入的历史最高分。
    pub fn new(best_score: u64, rng: &mut Rng) -> Self {
        let mut s = Self {
            board: [0u32; 16],
            score: 0,
            best_score,
            game_over: false,
        };
        s.spawn_tile(rng);
        s.spawn_tile(rng);
        s
    }

    /// 从已有棋盘构造（用于存档恢复等），自动重新计算 game_over。
    pub fn from_board(board: [u32; 16], score: u64, best_score: u64) -> Self {
        let game_over = is_board_over(&board);
        Self {
            board,
            score,
            best_score: best_score.max(score),
            game_over,
        }
    }

    /// 在随机空格生成 1 个新块（90% 为 2，10% 为 4）。
    pub fn spawn_tile(&mut self, rng: &mut Rng) {
        let empty: Vec<usize> = (0..16).filter(|&i| self.board[i] == 0).collect();
        if empty.is_empty() {
            return;
        }
        let idx = empty[rng.below(empty.len())];
        self.board[idx] = rng.next_tile_value();
    }

    /// 执行一次方向移动；返回棋盘是否发生变化（有效移动）。
    pub fn apply_move(&mut self, dir: Direction, rng: &mut Rng) -> bool {
        if self.game_over {
            return false;
        }
        let mut next_board = self.board;
        let mut gained: u64 = 0;
        for line in 0..4 {
            let idxs = line_indices(dir, line);
            let input = [self.board[idxs[0]], self.board[idxs[1]], self.board[idxs[2]], self.board[idxs[3]]];
            let (out, score_gained) = slide_line(input);
            gained += score_gained;
            next_board[idxs[0]] = out[0];
            next_board[idxs[1]] = out[1];
            next_board[idxs[2]] = out[2];
            next_board[idxs[3]] = out[3];
        }

        if next_board == self.board {
            return false;
        }

        self.board = next_board;
        self.score += gained;
        if self.score > self.best_score {
            self.best_score = self.score;
        }
        self.spawn_tile(rng);
        self.game_over = is_board_over(&self.board);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_board_has_two_tiles_of_2_or_4() {
        let mut rng = Rng::new(42);
        let s = GameState::new(0, &mut rng);
        assert_eq!(s.board.iter().filter(|&&v| v != 0).count(), 2);
        for &v in &s.board {
            assert!(v == 0 || v == 2 || v == 4);
        }
        assert_eq!(s.score, 0);
        assert!(!s.game_over);
    }

    #[test]
    fn deterministic_with_same_seed() {
        let mut r1 = Rng::new(2026);
        let mut r2 = Rng::new(2026);
        let mut s1 = GameState::new(0, &mut r1);
        let mut s2 = GameState::new(0, &mut r2);
        assert_eq!(s1, s2);
        for _ in 0..30 {
            s1.apply_move(Direction::Left, &mut r1);
            s2.apply_move(Direction::Left, &mut r2);
        }
        assert_eq!(s1, s2);
    }

    #[test]
    fn slide_line_merge_rules() {
        assert_eq!(slide_line([2, 2, 2, 2]), ([4, 4, 0, 0], 8));
        assert_eq!(slide_line([4, 2, 2, 0]), ([4, 4, 0, 0], 4));
        assert_eq!(slide_line([2, 2, 4, 0]), ([4, 4, 0, 0], 4));
        assert_eq!(slide_line([2, 4, 2, 2]), ([2, 4, 4, 0], 4));
        assert_eq!(slide_line([2, 0, 2, 4]), ([4, 4, 0, 0], 4));
        assert_eq!(slide_line([4, 4, 8, 8]), ([8, 16, 0, 0], 24));
        assert_eq!(slide_line([0, 0, 0, 0]), ([0, 0, 0, 0], 0));
    }

    #[test]
    fn four_directions_move_and_compress() {
        let mut rng = Rng::new(7);
        let mut base = [0u32; 16];
        base[0] = 2;
        base[1] = 2;
        base[5] = 4;

        // Left: row0 [2,2,0,0] -> [4,0,0,0], row1 [0,4,0,0] -> [4,0,0,0]; plus 1 spawned tile -> 3 non-zero total
        let mut s = GameState::from_board(base, 0, 0);
        assert!(s.apply_move(Direction::Left, &mut rng));
        assert_eq!(s.board[0], 4);
        assert_eq!(s.board[4], 4);
        assert_eq!(s.score, 4);
        assert_eq!(s.board.iter().filter(|&&v| v != 0).count(), 3);

        // Right
        let mut s = GameState::from_board(base, 0, 0);
        assert!(s.apply_move(Direction::Right, &mut rng));
        assert_eq!(s.board[3], 4);
        assert_eq!(s.board[7], 4);

        // Up: 用专门构造能向上移动/合并的棋盘：col1 的 (1,1)=2 顶到 (0,1) 与原 (0,1)=2 合并为 4；(2,0)=4 上移到 (0,0) 为 4
        let mut up_board = [0u32; 16];
        up_board[1] = 2;
        up_board[5] = 2;
        up_board[8] = 4;
        let mut s = GameState::from_board(up_board, 0, 0);
        assert!(s.apply_move(Direction::Up, &mut rng));
        assert_eq!(s.board[0], 4);
        assert_eq!(s.board[1], 4);
        assert_eq!(s.score, 4);
        // 合并成 2 个块后再随机生成 1 个新块 -> 共 3 个非空格
        assert_eq!(s.board.iter().filter(|&&v| v != 0).count(), 3);

        // Down: col0 的 2 落到 row3 col0 (board[12])；col1 的 2(row0), 4(row1) 向下 -> 4 在底 board[13]，2 在其上 board[9]
        let mut s = GameState::from_board(base, 0, 0);
        assert!(s.apply_move(Direction::Down, &mut rng));
        assert_eq!(s.board[12], 2);
        assert_eq!(s.board[9], 2);
        assert_eq!(s.board[13], 4);
    }

    #[test]
    fn invalid_move_does_not_spawn_or_score() {
        let mut rng = Rng::new(99);
        let mut board = [0u32; 16];
        board[0] = 2;
        board[1] = 4;
        board[2] = 8;
        board[3] = 16;
        let mut s = GameState::from_board(board, 10, 20);
        assert!(!s.apply_move(Direction::Left, &mut rng));
        assert_eq!(s.board, board);
        assert_eq!(s.score, 10);
        assert_eq!(s.best_score, 20);
    }

    #[test]
    fn best_score_updates_and_survives_new_game() {
        let mut rng = Rng::new(5);
        let mut board = [0u32; 16];
        board[0] = 4;
        board[1] = 4;
        let mut s = GameState::from_board(board, 0, 100);
        assert!(s.apply_move(Direction::Left, &mut rng));
        assert_eq!(s.score, 8);
        assert_eq!(s.best_score, 100); // 8 未超过历史 100

        s.score = 120;
        if s.score > s.best_score {
            s.best_score = s.score;
        }
        assert_eq!(s.best_score, 120);

        let fresh = GameState::new(s.best_score, &mut rng);
        assert_eq!(fresh.score, 0);
        assert_eq!(fresh.best_score, 120);
    }

    #[test]
    fn game_over_detection() {
        // 满盘但棋盘格交错无相邻相等 -> 死局
        let mut board = [0u32; 16];
        for r in 0..4 {
            for c in 0..4 {
                board[r * 4 + c] = if (r + c) % 2 == 0 { 2 } else { 4 };
            }
        }
        assert!(is_board_over(&board));

        // 改一个格子使其相邻可合并 -> 非死局
        board[0] = 4; // 现在 board[0]=4 与 board[1]=4 相邻
        assert!(!is_board_over(&board));

        // 有空格 -> 非死局
        board[15] = 0;
        assert!(!is_board_over(&board));
    }

    #[test]
    fn moves_ignored_after_game_over() {
        let mut board = [0u32; 16];
        for r in 0..4 {
            for c in 0..4 {
                board[r * 4 + c] = if (r + c) % 2 == 0 { 2 } else { 4 };
            }
        }
        let mut s = GameState::from_board(board, 500, 600);
        assert!(s.game_over);
        let mut rng = Rng::new(3);
        assert!(!s.apply_move(Direction::Left, &mut rng));
        assert_eq!(s.board, board);
    }

    #[test]
    fn valid_move_spawns_exactly_one_new_tile() {
        let mut rng = Rng::new(1234);
        let mut board = [0u32; 16];
        // 4 个互不相同的数字放在第一行，避免合并
        board[0] = 2;
        board[1] = 4;
        board[2] = 8;
        board[3] = 16;
        board[4] = 32; // 第二行单独一个 -> 向左滑动时会移动到第 2 行开头（已经在开头所以只上移/左移会变化吗？board[4]=32 左移不动）
        // 改放到 board[7] 让它左移产生位移
        board[4] = 0;
        board[7] = 32;
        let mut s = GameState::from_board(board, 0, 0);
        let before_nonzero = 5;
        assert!(s.apply_move(Direction::Left, &mut rng));
        let after_nonzero = s.board.iter().filter(|&&v| v != 0).count();
        assert_eq!(after_nonzero, before_nonzero + 1);
        assert_eq!(s.score, 0); // 无合并则不加分
    }
}
