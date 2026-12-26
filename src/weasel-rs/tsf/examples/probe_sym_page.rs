fn dump(c: &mut weasel_tsf_rs::client::Client, label: &str, kc: u32) {
    let resp = c.process_key(kc).1;
    let txt = weasel_tsf_rs::client::decode_response(&resp);
    let cands = txt.lines().find_map(|l|l.strip_prefix("ctx.cand="))
        .map(weasel_tsf_rs::cand::parse_candidates).unwrap_or_default();
    let pre = txt.lines().find_map(|l|l.strip_prefix("ctx.preedit=")).unwrap_or("");
    let s: Vec<String> = cands.iter().map(|x|x.text.clone()).collect();
    println!("{label:<18} preedit={pre:?} n={} {:?}", s.len(), s);
}
fn main() {
    let mut c = match weasel_tsf_rs::client::Client::connect() { Ok(x)=>x, Err(e)=>{println!("{e}");return;} };
    if !c.start_session() { println!("session fail"); return; }
    dump(&mut c, "slash", '/' as u32);
    dump(&mut c, "x", 'x' as u32);
    dump(&mut c, "l", 'l' as u32);
    dump(&mut c, "dot .", '.' as u32);
    dump(&mut c, "dot . again", '.' as u32);
    c.end_session();
    let mut c = weasel_tsf_rs::client::Client::connect().unwrap();
    c.start_session();
    dump(&mut c, "slash", '/' as u32);
    dump(&mut c, "x", 'x' as u32);
    dump(&mut c, "l", 'l' as u32);
    dump(&mut c, "equal =", '=' as u32);
    dump(&mut c, "equal = again", '=' as u32);
    c.end_session();
}
