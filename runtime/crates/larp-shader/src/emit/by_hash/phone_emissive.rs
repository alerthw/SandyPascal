// PHONE_EMISSIVE: code rules applied only to the phone-screen pair (mesh 5cbcffe7dfa18da4, pixel 909d7b7af414d9e0).
// Kept apart from CODE so other 909d draws (lamps, taillights, other screens) keep the title's 1/L.
[
    // The phone's screen, the program that draws it (909d7b7af414d9e0, PS_DeferredTextured,
    // drawn as a mesh, after the phone's body with 68cf7088c42fc83f): its emissive in the
    // G-buffer (mrt5, RGB9E5-like) is the screen's colour times the lux buffer's second dword
    // (`s_buffer_load_dword .., s[56:59], 0x4`), 1/L. L is ComputeLuxCompressionInfoSmooth's
    // level (3fe821a8916a4564: [L, 1/L, 8, 1/8]): it rises with the scene's luminance up to its
    // cap, 256, and the lighting (TL_PS_*EMISSIVE) multiplies the emissive back by L. On the
    // screen the phone is then its colour times the exposure alone: readable in the evening
    // (L 10.7, exposure 0.205), a thousand times darker at noon (L 256, exposure 1.97e-4),
    // black under its reflection.
    //
    // The replacement takes max(1/L, L^1.5/2048) in place of 1/L, in both of the program's
    // ways to the emissive (0x1638 and 0x172c): unchanged up to L = 21 (night, true evening),
    // 2 in place of 1/256 at L = 256. At noon (L 256, exposure 1.97e-4) the screen is then its
    // colour times 2 * 256 * 1.97e-4 = 0.10 linear (sRGB ~0.35), a fourth of the pack's /512
    // ramp and half of 0.9.1/0.9.2's /1024 value. The /1024 value over-exposed bright phone
    // screens for players on the title's default exposure/gamma (#72); /2048 keeps the phone
    // readable in daylight without clipping even with default exposure, while staying above
    // PR #36's 1/64 cap (which left it nearly black). L^1.5/2048 is taken on the bits:
    // b + b/2 less 0x25400000 (exact at powers of two, within 8% between them; 0 if that
    // borrows). Both dwords are loaded into s[6:7],
    // s9 holds b/2: none of the three is read again after 0x1638 (the only branch from there
    // goes forward). The lux values are positive, so the unsigned maximum of their bits is
    // that of the numbers. For lack of room, the channels lose their `v_min_f32 .., 65000`:
    // the `v_med3_f32 .., 0, 65408` after it still clamps them, at the format's largest value.
    Code {
        len: 7040,
        fnv: 0x9d88_3fda_e7bb_eed0,
        from: 0x1638,
        to: 0x166c,
        every_host: true,
        words: &[
            0xF424_019C, // s_buffer_load_dwordx2 s[6:7], s[56:59], 0x0: L, 1/L
            0xFA00_0000,
            0x7E38_0284, // v_mov_b32 v28, 4 (the title's)
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x9009_8106, // s_lshr_b32 s9, s6, 1
            0x8006_0906, // s_add_u32 s6, s6, s9
            0x8086_FF06, // s_sub_u32 s6, s6, lit(0x25400000): L^1.5/2048
            0x2540_0000,
            0x8506_0680, // s_cselect_b32 s6, 0, s6
            0x8486_0706, // s_max_u32 s6, s6, s7
            0x0E20_2606, // v_mul_legacy_f32 v16, s6, v19
            0x0E22_2806, // v_mul_legacy_f32 v17, s6, v20
            0x0E24_2C06, // v_mul_legacy_f32 v18, s6, v22
        ],
    },
    // The same program, its other way (the emissive with the normal packed beside it): the
    // load (s4 in the title's) into s[6:7]...
    Code {
        len: 7040,
        fnv: 0x9d88_3fda_e7bb_eed0,
        from: 0x172c,
        to: 0x1734,
        every_host: true,
        words: &[
            0xF424_019C, // 172c s_buffer_load_dwordx2 s[6:7], s[56:59], 0x0: L, 1/L
            0xFA00_0000, // 1730
        ],
    },
    // ...and the factor where it is used.
    Code {
        len: 7040,
        fnv: 0x9d88_3fda_e7bb_eed0,
        from: 0x176c,
        to: 0x1798,
        every_host: true,
        words: &[
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x9009_8106, // s_lshr_b32 s9, s6, 1
            0x8006_0906, // s_add_u32 s6, s6, s9
            0x8086_FF06, // s_sub_u32 s6, s6, lit(0x25400000): L^1.5/2048
            0x2540_0000,
            0x8506_0680, // s_cselect_b32 s6, 0, s6
            0x8486_0706, // s_max_u32 s6, s6, s7
            0x0E26_2606, // v_mul_legacy_f32 v19, s6, v19
            0x0E28_2806, // v_mul_legacy_f32 v20, s6, v20
            0x0E2C_2C06, // v_mul_legacy_f32 v22, s6, v22
            0x0E40_3B1B, // v_mul_legacy_f32 v32, v27, v29
        ],
    },
]
