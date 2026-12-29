//! Stage 1 PoC: verify pure-Rust `rusty-opus` + `ogg` against libsndfile 1.2.2 Opus samples
//! (synthetic + real voice/music samples when present).

#[cfg(feature = "audio-opus")]
#[test]
fn opus_decoder_poc_all_samples() {
    use ogg::PacketReader;
    use rusty_opus::OpusDecoder;
    use std::fs::File;
    use std::io::BufReader;
    use std::path::Path;
    use std::time::Instant;

    let samples: &[(&str, u16, f64)] = &[
        ("/models/work/pyro/samples-opus/voice_17k_24k_mono.opus", 1, 3.0),
        ("/models/work/pyro/samples-opus/voice_30s_17k_24k_mono.opus", 1, 30.0),
        ("/models/work/pyro/samples-opus/music_24k_24k_mono.opus", 1, 6.0),
        ("/models/work/pyro/samples-opus/music_30s_24k_mono.opus", 1, 30.0),
        ("/models/work/pyro/samples-opus/upgrade_96k_48k_stereo.opus", 2, 4.0),
        ("/models/work/pyro/samples-opus/voice_1s_24k_mono.opus", 1, 1.0),
        ("/models/work/pyro/samples-opus/silence_24k_mono.opus", 1, 1.0),
        ("/models/work/drascula/tmp/music/clip_opus_mono.ogg", 1, 20.0),
        ("/models/work/drascula/tmp/music/voice_opus17.ogg", 1, 6.56),
        ("/models/work/drascula/remake/voice/q/c_opus_c0.8.ogg", 1, 6.56),
        ("/models/work/drascula/remake/voice/q/c_opus_c0.9.ogg", 1, 6.56),
        ("/models/work/drascula/remake/voice/q/c_opus_c0.95.ogg", 1, 6.56),
    ];

    let mut tested = 0usize;
    for &(path_str, expected_ch, expected_dur) in samples {
        let path = Path::new(path_str);
        if !path.exists() {
            eprintln!("skipping missing sample: {}", path.display());
            continue;
        }
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or(path_str);
        let file = File::open(path).expect("open sample");
        let mut reader = PacketReader::new(BufReader::new(file));

        let mut pre_skip: u64 = 0;
        let mut channels: u16 = 0;
        let mut decoder: Option<OpusDecoder> = None;
        let mut pcm = vec![0.0_f32; 5760 * 2];
        let mut raw_frames: u64 = 0;
        let mut last_gp: u64 = 0;
        let mut packets: usize = 0;
        let mut seen_tags = false;

        let t0 = Instant::now();
        let mut init_ms = 0.0;
        while let Some(pkt) = reader.read_packet().expect("read ogg packet") {
            if pkt.data.starts_with(b"OpusHead") {
                assert!(pkt.data.len() >= 19, "{name}: OpusHead too short");
                channels = pkt.data[9] as u16;
                pre_skip = u16::from_le_bytes([pkt.data[10], pkt.data[11]]) as u64;
                assert_eq!(channels, expected_ch, "{name}: channel count mismatch");
                let ti = Instant::now();
                decoder = Some(
                    OpusDecoder::new(48_000, channels as usize).expect("OpusDecoder::new"),
                );
                init_ms = ti.elapsed().as_secs_f64() * 1000.0;
                continue;
            }
            if !seen_tags && pkt.data.starts_with(b"OpusTags") {
                seen_tags = true;
                continue;
            }
            if pkt.data.is_empty() {
                continue;
            }
            let dec = decoder.as_mut().expect("OpusHead before audio packets");
            let n = dec
                .decode(&pkt.data, 5_760, &mut pcm)
                .unwrap_or_else(|e| panic!("{name}: decode failed at pkt {packets}: {e:?}"));
            let total = n * channels as usize;
            for &s in &pcm[..total] {
                assert!(s.is_finite(), "{name}: non-finite sample at pkt {packets}");
            }
            raw_frames += n as u64;
            if pkt.absgp_page() > last_gp {
                last_gp = pkt.absgp_page();
            }
            packets += 1;
        }
        let elapsed = t0.elapsed().as_secs_f64().max(1e-6);
        let effective_frames = last_gp.saturating_sub(pre_skip);
        let dur_from_gp = effective_frames as f64 / 48_000.0;
        let dur_from_pcm = raw_frames.saturating_sub(pre_skip) as f64 / 48_000.0;
        let speed_x = expected_dur / elapsed;

        eprintln!(
            "[PoC] {name:30} ch={channels} pre_skip={pre_skip:3} pkts={packets:4} \
             dur_gp={dur_from_gp:.3}s dur_pcm={dur_from_pcm:.3}s init={init_ms:.2}ms speed={speed_x:.1}x"
        );
        assert!(packets > 0, "{name}: no audio packets");
        assert!(
            (dur_from_gp - expected_dur).abs() <= 0.050,
            "{name}: duration error > 50ms: got {dur_from_gp:.4}s expected {expected_dur:.4}s"
        );
        tested += 1;
    }
    eprintln!("[PoC] tested {tested}/{} samples successfully", samples.len());
}
