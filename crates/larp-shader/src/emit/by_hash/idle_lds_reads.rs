// The entries of `by_hash::IDLE_LDS_READS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // - CS_ScanMip0-3: the lanes with an odd x or y at the reads of the 2 x 2 reduction
    //   (0x3d4-0x43c in ScanMip0, 0x338-0x398 in ScanMip1-3; the addresses are made under the
    //   same mask: v19 at 0x424 of ScanMip0 still holds a gathered texel in the other lanes),
    //   three of four lanes at the second reduction (0x510-0x550 / 0x464-0x4ac), and every
    //   lane but thread 0 at 0x5dc / 0x534.
    // - CS_TemporalResolve2_Opaque_FrameStatistics: the lanes without work (s6 at 0x520) at the
    //   reads of the 8 x 8 cache (0x67c-0xb5c), and every lane but thread 0 at 0x1fc0.
    // - CS_GenerateShadowMasks_HairOnly: the read at 0x7ad8, which the wave-wide branches keep
    //   under EXEC as a guard; CS_GenerateShadowMasks / _Raytraced: the same read at 0x7aa8 /
    //   0x7a18.
    // - CS_Tiling_Generate_Opaque: in the class loop the read of LDS[0] at 0x49c by the lanes
    //   that are not in it (their address register holds a gathered value's bits), and every
    //   lane but thread 0 at the read at 0x758 behind it.
    0x3c196d81eca7ff15, // CS_ScanMip0
    0xacf14a70f37fb012, // CS_ScanMip1
    0xf79824724d8e2daf, // CS_ScanMip2
    0xf0aa2b1e79275592, // CS_ScanMip3
    0x71883e40620a567a, // CS_TemporalResolve2_Opaque_FrameStatistics
    0x0a5ecfee6b79e13b, // CS_GenerateShadowMasks_HairOnly
    0xbc76c37f9fa3672b, // CS_GenerateShadowMasks
    0x12b0005a30bc18a9, // CS_GenerateShadowMasks_Raytraced
    0x2cc4c197ee29e291, // CS_Tiling_Generate_Opaque
    // - CS_TraceShadowRays_ScreenSpaceOnlyFullRes (whole.rs, WaveWide): the read of LDS[0] at
    //   0x6324, whose address v1 is set to 0 at 0x631c under the EXEC of 0x6318 only.
    0xeb9a057a81d18c42, // CS_TraceShadowRays_ScreenSpaceOnlyFullRes
    // - CS_DensityShadowMapMips: three reductions through LDS, each under an EXEC that a
    //   `v_cmpx_eq_u32` on the lane's coordinate bits narrows in front of an `s_cbranch_execz`
    //   the translation leaves out (0xf4 / 0xf8 with the reads 0x11c-0x188, 0x1e4 / 0x1e8 with
    //   0x22c-0x254, 0x2cc / 0x2d0 with 0x318-0x348); the address registers are made under the
    //   same mask, and a lane outside it holds a float's bits there: an NVIDIA card with its
    //   shader error reporting on stops the program at such a read ("Out-Of-Range Address").
    0x5b2ce592c3a5dd09, // CS_DensityShadowMapMips
    // - CS_TV_Tiled and TV_Tiled_LocalLights: the read of the tile's max and min words (LDS[0]
    //   and LDS[1], 0x4c4 / 0x4e4) by the lanes that `v_cmpx_eq_u32 exec, 0, v14` and the
    //   `s_andn2_b64` after it (0x454-0x470 / 0x468-0x490) take out of EXEC: v22, the address
    //   register, is set to 0 under that EXEC (0x4ac / 0x4d4), and a lane outside it still holds
    //   a gathered texel's bits there (`image_gather4_lz v[20:23]`, 0xe8 / 0xf8).
    0x5dc3b25986622949, // CS_TV_Tiled
    0x6f225b641c5b0708, // TV_Tiled_LocalLights
    // The other programs that read LDS in a form with skips or early-outs left out and have no
    // replacement shader: the same holds for each (every `ds_read` behind a branch left out is
    // reached by the lanes the console kept from it), the places not listed one by one.
    0x03e3e26783a5799b, // CS_RayBudgeting_Cull_RayBinning
    0x119ee96f602f1668, // CS_MergeQuads
    0x55679a0547649d0b, // CS_Tree_BatchCull
    0x647443e8b7b68415, // CS_GeneratePowerOfTwoMips
    0x7168dd781ca7efb9, // CS_RayPrePass_Opaque_SSR
    0x78c04f8d197a2904, // CS_AmbientMapSkyClassified32
    0x7c4002c5baa28f33, // CS_GenerateNonPowerOfTwoAlongYMips
    0x89d08e561897d4e5, // CS_Tree_BatchCull_ImposterOnly
    0xd2b169b82f67ec5b, // CS_RayPrePass_Alpha
    0xdd411d22d78b3625, // CS_GenerateRayBins
    0xdf3cf10a274e26ca, // CS_Emit_Static_Cylinder
    0xe24dff38794241ab, // CS_AmbientMapSkyClassified16
    0xeae3498e6553afa8, // CS_CalcRasterClassificationListCounts
    0xe798cc38df9dabc0, // CS_LightMapPropagate
    0xf8f50ab85e7b10bb, // CS_DrawBatch
    0xcbf9b65f2249ba96, // CS_CullWaterPatchesUsingCalmingInfo (#3531 / #2404)
    0xbad01f53f53248e5, // plane-shot LDS fault (#3531 / #2410)
    // TemporalResolve1_Alpha and CS_CalcRTClassificationListCounts: a group-memory read from
    // lanes outside EXEC (frontier 96e6ddc, larp PR #4059; via SousaTrashBin/larp 959b4f0).
    0x34992f2b65a789a5, // TemporalResolve1_Alpha
    0x67353810417f6c19, // CS_CalcRTClassificationListCounts
    // Additional high-shadow / hair-shadow / compute passes whose inactive lanes hold stale
    // addresses (float bits or picture rows) at LDS reads; notably 0x2889 (whole-tile hair
    // shadow mask) and 0x888a (hair-only shadow mask), active with shadow settings raised to
    // High and confirmed to hang AMD GPUs (0x887A0006) without idle-lane LDS clamping.
    0x070a_5e1b_3f1b_d670,
    0x0ffd_3b91_1e35_e7d0,
    0x105a_79da_d3c5_dfbf,
    0x1127_6d0c_8bbe_180a,
    0x1e39_de85_388c_6540,
    0x24a8_3bd1_f400_880f,
    0x2889_c213_28c6_9e58,
    0x2da4_beb3_8650_9b77,
    0x38a6_5783_327c_30b6,
    0x3931_481a_3e2f_f49f,
    0x3b4f_6eb5_edb7_9848,
    0x3c9d_23fa_83d6_3d43,
    0x3eed_5349_5087_63fb,
    0x4031_c6c0_5fa7_ec48,
    0x407d_9e8a_4dae_72e5,
    0x5787_51e8_c166_1b17,
    0x5c62_24a6_bc3a_4066,
    0x6b1e_c09d_ad51_d662,
    0x7031_554d_409c_394f,
    0x888a_f37a_584a_cf98,
    0x926c_46ba_b3b8_6bd6,
    0x95ef_e597_345a_9e17,
    0x98fe_f92f_7a6d_825e,
    0x9b0e_0aa2_2013_6c9b,
    0xb208_a056_b297_b48d,
    0xc41e_e784_53b1_eed8,
]
