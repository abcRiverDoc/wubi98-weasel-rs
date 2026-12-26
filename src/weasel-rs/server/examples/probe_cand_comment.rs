//! 临时探针（PowerShell 运行）：送指定按键序列，解析候选 text+comment。
use weasel_core::pipe::PipeClient;

const IPC_ECHO: u32 = 0x8001;
const IPC_START_SESSION: u32 = 0x8002;
const IPC_END_SESSION: u32 = 0x8003;
const IPC_PROCESS_KEY: u32 = 0x8004;
const PIPE_NAME: &str = "WeaselNamedPipe";

struct C { pipe: PipeClient, sid: u32 }
impl C {
    fn connect() -> Result<Self, String> {
        let user = std::env::var("USERNAME").unwrap_or_default();
        let pipe = PipeClient::connect(&user, PIPE_NAME).map_err(|e| format!("{e:?}"))?;
        Ok(Self { pipe, sid: 0 })
    }
    fn tx(&self, msg: u32, wp: u32, lp: u32) -> Vec<u8> {
        let mut b = [0u8; 12];
        b[0..4].copy_from_slice(&msg.to_le_bytes());
        b[4..8].copy_from_slice(&wp.to_le_bytes());
        b[8..12].copy_from_slice(&lp.to_le_bytes());
        let _ = self.pipe.write(&b);
        self.pipe.read(65536).unwrap_or_default()
    }
    fn start(&mut self) { self.sid = { let r = self.tx(IPC_START_SESSION,0,0); if r.len()>=4 {u32::from_le_bytes([r[0],r[1],r[2],r[3]])} else {0} }; }
    fn end(&self) { if self.sid!=0 { let _=self.tx(IPC_END_SESSION,0,self.sid); } }
    fn key(&self, kc: u32) -> String {
        let r = self.tx(IPC_PROCESS_KEY, kc, self.sid);
        let u: Vec<u16> = r[4..].chunks_exact(2).map(|c|u16::from_le_bytes([c[0],c[1]])).collect();
        String::from_utf16_lossy(&u)
    }
}

fn main() {
    let mut c = match C::connect() { Ok(c)=>c, Err(e)=>{eprintln!("connect fail (请用 PowerShell): {e}"); std::process::exit(2);} };
    if c.tx(IPC_ECHO,0,0).is_empty() { std::process::exit(2); }
    let seqs: Vec<(&str, Vec<u32>)> = vec![
        ("skce (可能)", vec![b's' as u32, b'k' as u32, b'c' as u32, b'e' as u32]),
        ("khlg (中国)", vec![b'k' as u32, b'h' as u32, b'l' as u32, b'g' as u32]),
    ];
    for (name, keys) in seqs {
        c.start();
        println!("\n=== {name} ===");
        for (i,kc) in keys.iter().enumerate() {
            let r = c.key(*kc);
            if i == keys.len()-1 {
                for line in r.lines() {
                    if let Some(v) = line.strip_prefix("ctx.cand=") {
                        let cands = weasel_tsf_rs::cand::parse_candidates(v);
                        for cd in cands.iter().take(6) {
                            println!("  cand={:?} comment={:?}", cd.text, cd.comment);
                        }
                    }
                }
            }
        }
        c.end();
    }
}
