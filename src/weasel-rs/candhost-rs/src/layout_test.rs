//! 共享内存布局自检（编译进 binary 的 cfg(test) 模块由 main.rs 引用）。
//! 期望值来自 C++ `probe/_gputest/cand_sm.h` + MSVC x64 编译期 offsetof 实测。
#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn ball_sm_layout_matches_cpp() {
        assert_eq!(size_of::<BallSM>(), 1200, "CandBallSM 大小");
        assert_eq!(offset_of!(BallSM, x0), 0);
        assert_eq!(offset_of!(BallSM, r), 16);
        assert_eq!(offset_of!(BallSM, selected), 28);
        assert_eq!(offset_of!(BallSM, text), 32);
        assert_eq!(offset_of!(BallSM, seq), 160);
        assert_eq!(offset_of!(BallSM, comment), 176);
    }

    #[test]
    fn cand_sm_layout_matches_cpp() {
        assert_eq!(size_of::<CandSM>(), 19632, "CandSM 大小");
        assert_eq!(offset_of!(CandSM, magic), 0);
        assert_eq!(offset_of!(CandSM, ready), 4);
        assert_eq!(offset_of!(CandSM, seq), 8);
        assert_eq!(offset_of!(CandSM, ack_seq), 12);
        assert_eq!(offset_of!(CandSM, cmd), 16);
        assert_eq!(offset_of!(CandSM, x), 20);
        assert_eq!(offset_of!(CandSM, y), 24);
        assert_eq!(offset_of!(CandSM, w), 28);
        assert_eq!(offset_of!(CandSM, h), 32);
        assert_eq!(offset_of!(CandSM, count), 36);
        assert_eq!(offset_of!(CandSM, host_pid), 40);
        assert_eq!(offset_of!(CandSM, hud), 44);
        assert_eq!(offset_of!(CandSM, face), 300);
        assert_eq!(offset_of!(CandSM, balls), 428);
    }

    #[test]
    fn gpu_ball_layout_matches_cpp() {
        assert_eq!(size_of::<GpuBall>(), 48, "GpuBall x64 大小");
        assert_eq!(offset_of!(GpuBall, text), 16);
        assert_eq!(offset_of!(GpuBall, seq), 24);
        assert_eq!(offset_of!(GpuBall, r), 32);
        assert_eq!(offset_of!(GpuBall, selected), 44);
        assert_eq!(offset_of!(GpuBall, comment), 48 - 8); // 48 是整个结构大小，comment 在 40
    }
}
