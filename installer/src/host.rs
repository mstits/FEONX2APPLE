use super::*;
use regex::Regex;

// Pinned before any rewrite, including headers consumed by multiple call sites.
const PINS: &[(&str, &str)] = &[
    (
        "host/user_select_mac.h",
        "4c0d9bb29556804809c94336471147d5aa10a76a512a49b8941df40da672d59c",
    ),
    (
        "host/modal_alert_mac.h",
        "08301e6f1861812f953a39683b0713e0b56c52fbde97546360a5031298e0f133",
    ),
    (
        "host/home_quit_mac.h",
        "a43a62f5d3569ca389ea0c52777140cd6b76859bb33bdbbd9f839e91474f6804",
    ),
    (
        "host/front_text_apple.h",
        "5f97910d7af63accec563330f183c085c2e3bbbd1b187f61f12392bb26579445",
    ),
    (
        "host/front_role.h",
        "0892980e570ae97aba9d50c028fc1c223f873bd794ae80bf04c6dd8d9ba7d799",
    ),
    (
        "host/front_mac_settings.h",
        "19c74b18f836f3ae0e7cb214519bd07128a5f56e01fd5f9ca528b688d8c611d6",
    ),
    (
        "host/front_mac_prefs.h",
        "b80836970f565497d408d9fc0cc1d9757affe7c3c173bd25d021de0e45affc74",
    ),
    (
        "host/front_mac_live_settings_mac.inc",
        "a12e6d59ef27868772dd5f5e01c1c8ef9756b688828d74603c060aeb2003c721",
    ),
    (
        "host/front_mac.m",
        "bbc4b89ca06157854a6a40b1ca9deb46c78f76c4d47c731d9d1aab475a43f2c7",
    ),
    (
        "host/front_hdr_apple.h",
        "8242f228a4e5b97817f410e3bd19e4d50aee3c7665b26b500fd36d7fd82bdf7f",
    ),
    (
        "host/err_dialog_mac.h",
        "ec96f0b282a3f27c200ded3b4f09087dcf20f3e160bd37519f7a89f28c513334",
    ),
    (
        "gfx/vk/hle_vk.m",
        "090eb43be743482734ef0964c9203447a977b367dd227098ac72a960b2026dbd",
    ),
    (
        "gfx/nvn/nvn_fstep.h",
        "7daf684fe4ea0e34b3fac1ae753915bcbf514f49c8cd4874503de897e50d4a94",
    ),
    (
        "mac/mac_menu_l10n.json",
        "8f8f43aa9cad6c08defb17cb2c27b5bf34591629c1a8dddc44941b8f4c505bfc",
    ),
    (
        "host/steam_input.h",
        "86ed107be0b64fbf0b5834ec4a99bdf2c45bf6ca83debfa8327b3b195531df15",
    ),
    (
        "host/save_sync.h",
        "bc8ea8350b2dc484ec36c7aff933580fd3c3c0665dba18a7d0f8a4e88f8803c6",
    ),
    (
        "host/save_sync.c",
        "2de4eecad7c185590d794965a576b88c4302896543f44baa27c80b8166eaa3fd",
    ),
    (
        "host/programs_tsv.h",
        "4feed698be25d6699487a48fe4c7a962cada60804cb737cbeb4d458697b1c5d1",
    ),
    (
        "host/pad_xusb.h",
        "1d25cdc0b6b5a1105de559739a14fd9da7c6ec2ad6d635334f53807e441880c5",
    ),
    (
        "host/pad_steam.h",
        "d081d4597387c589559f2727965c67574a09d9435a24bac7c0ff8404967779a3",
    ),
    (
        "host/pad_pro.h",
        "c0606d18e4067515b921d9c0190a6d85db74182e0d72ee80688d2799e7ee6c50",
    ),
    (
        "host/pad_motion.h",
        "a3bb735d38698af3633e623a39734395f698bd52eff212a20e7f95eba9c1cc33",
    ),
    (
        "host/pad_map.h",
        "bb65f316af125972244d3226a63e6eafa0ed4b7a2f050b666c77872d5e395505",
    ),
    (
        "host/pad_jc1_mac.h",
        "2186c470efd5085e79f4e1783f33e8530918e2c5ee4b8517c2832be30f866e55",
    ),
    (
        "host/pad_hid_mac.h",
        "ba80b39feadc20d98e6c659d3237efa1b3a5e2ba298a336b528c069e18771b3c",
    ),
    (
        "host/pad_hid.h",
        "5c72f2ffafd4f43ca27af2dad8968d0d30858b0bce584dedde30d113e2f47c39",
    ),
    (
        "host/pad_gip_mac.h",
        "4891aada4901c109e2699fd176b5dc222f4565d35f23a2e555fd838c77930491",
    ),
    (
        "host/pad_gip.h",
        "94d3054cdba280b55ae426d26d0a3ef4e75daa5e36a244aab89a5a5cf895934e",
    ),
    (
        "host/pad_ds3.h",
        "0521bd31a71f74b8c14424abefaf2c6fee7773fb3f29b2ffc30b8d55517db12a",
    ),
    (
        "host/pad_apple.h",
        "dd924fcbdfc276ceefc73ac49121315da9810cf40a33bea91fc46eea53b5264c",
    ),
    (
        "host/motion_pro_mac.h",
        "db5d3eae2e79084db12362e9f12b37e3337bdd92e6a4507d46268f676739d6e9",
    ),
    (
        "host/motion_pro.h",
        "e722db7a8b675790ec178c24ffa809917767362215c390cece5b786dcbddaa89",
    ),
    (
        "host/motion_apple.h",
        "09d9941164019f9ba5c5383350ca7422e062fe2b5897ee39a48e80323d359e2b",
    ),
    (
        "host/mac_menu_l10n.h",
        "64f87a536b3877eed98ca558e3b262346207038c4d90238b0382d061a9221134",
    ),
    (
        "host/loader_teardown.inc",
        "65aed5ced36a3e8c2dcc50ba5041734d0df82c36997007dc9cc89e4bc2ef485c",
    ),
    (
        "host/loader.c",
        "d9f0da2a4de11df48d7fcc53410b2790c51b4dd48ed6d0072e4c294ccd883ffb",
    ),
    (
        "host/lan_discovery.m",
        "acacc72c096b7d6d6277133971166d59536463768753d8db6d820edfcce4def6",
    ),
    (
        "host/kbd_hid_mac.h",
        "b41b7d0e68c1339ad64411e1069cba92c3d2699e157e5bd9ac1a488044921647",
    ),
    (
        "host/input_preferences_mac.h",
        "14be1a89c89b34a0c899c95f1a5c7cddecd017e7507eade8774b3633d66fc1ad",
    ),
    (
        "host/home_quit.h",
        "0ef86136934247e5640e918fd9ebb2cbb3bd4db26fcf59fb177988089dced85d",
    ),
    (
        "host/hle_thread_teardown_decl.inc",
        "5e3d7b0ce6361fda2042c0d7c21396429fd3e2715e02e1b13d2a2ded3dbddf87",
    ),
    (
        "host/hle_thread_teardown.inc",
        "bd0291a6c59087a205a743f9e58d5640a77b49feb70bc790c138c17e82184de2",
    ),
    (
        "host/hle_thread.c",
        "f2ffb067efa55d42cb8692759d8025c955e3893e2cac8a856c309b61a7602402",
    ),
    (
        "host/hle_svc_teardown_decl.inc",
        "961ceba0e175962092b254d32dff72a4a983e14a32311c87ab2070e2d42c255d",
    ),
    (
        "host/hle_svc_teardown.inc",
        "9e1c7461b5645be895ec93b79ac85f7791ec0ed750a89f1e39abbac4d2831d2d",
    ),
    (
        "host/hle_svc.c",
        "ff090731cc2483fbc0b36a43ad9ff9c30ac606604378f10cfc4c81c16c34d575",
    ),
    (
        "host/hle_net_backend.c",
        "a91173b6c1c19d2c1b060eac3ac067c919375e43f1136b70b0fb634c34d2313c",
    ),
    (
        "host/hle_ldn.c",
        "27568e3c380041091edd98c6e049f6940ca4b2a8b22bdb03931e02c53c50730c",
    ),
    (
        "host/hle_hid.c",
        "6a939dd65b15156e1b63cd5b3a4f894856d4c4ef8c1e5772ed8507623c79d76d",
    ),
    (
        "host/hle_fs.c",
        "bbbfb62d9c6bf8bc1cc60d6f6e807fe67e445e34ac7e60c05782bb99134a551c",
    ),
    (
        "host/hle_audio_teardown_decl.inc",
        "5773af687bb27918758ca60f300b673c135e3d3fbe4098df5ae0c82d1fd99320",
    ),
    (
        "host/hle_audio_teardown.inc",
        "e1e0fc10c41ee436322230d34eb007c27f72f5e738f1a264cfc52ffdeae2f8bc",
    ),
    (
        "host/hle_audio.c",
        "98b0dd9bbde7cff979954715cdf3ff223534802990bc0cc48efd2c4873f0fbb3",
    ),
    (
        "host/front_mac_input.h",
        "9430c918ee428639bec7e39975551debf789e55e27864c7c1c9adb6ee260ba7f",
    ),
    (
        "host/dm_lan_peers.h",
        "71b7589f5493795b45d302be08686617987732ab15768af289a6f3098718833a",
    ),
    (
        "host/ctrl_prompt.h",
        "23a2bf3022d795946b418742322473eedc26cef93cd0b71ae4248d64681ded4f",
    ),
    (
        "host/controllers_mac.m",
        "d8835dbf5f149ddcf241c6425f8da09df200a7ba23d85a8777f5bf7664301548",
    ),
    (
        "host/controllers_mac.h",
        "b423203fbdaa37daefcd1914c823ff43c0458af959f3e13a35a42c1d0a8d598d",
    ),
    (
        "host/arh1.h",
        "ff84d296b3afe4158a8690c12cf387e406e867cb81d2d9957ba48b7ad01b3ca7",
    ),
    (
        "gfx/nvn/nvn_tex.h",
        "6345a38478027fa9eb2ea0a6c29bf887a7c746fe67df1e7ed42b66c9c8880ccd",
    ),
    (
        "gfx/nvn/nvn_owner.m",
        "432a48bc2582c0bf1961d93d2683ca3c3daf67bdca78651a98bb0617d9240a42",
    ),
    (
        "gfx/nvn/nvn_owner.h",
        "0f40d64e06a0cb5197d0985a53917ee60a7106277f4ddadaa09eb8f491cc0681",
    ),
    (
        "host/hle_ssl_apple.m",
        "ebdabd94f27e2a9be2aa957f1943b0b3365f19eebfa530c2aad9ed9979bc6698",
    ),
    (
        "third_party/stb_vorbis/stb_vorbis.c",
        "fb84b37852e9c46a8479bb06216982262ba0e5cafc79da6a61e5ebb1d6f83a7f",
    ),
    (
        "host/switch2_proto.h",
        "edca7b2b18ac8577db1598f8a462ad8dc8a7cf9f2d96aedb70f91dc2072b1544",
    ),
    (
        "host/probe.c",
        "2099264b3abfdf567a11192889760234097623cd09c93565378bc6377f4381d8",
    ),
    (
        "host/pad_switch2_apple.m",
        "baba52da5aa9c5269d01cefec8677989be58fd12a30aa84e7d5be6ab5aae394d",
    ),
    (
        "host/pad_switch2_apple.h",
        "8673ca8ae4772e231577503de761e60601c6c584e4cf42bfb5f28a710b681a18",
    ),
    (
        "host/pad_jc1.h",
        "4d2541d7454372a1fa4c13f6642b9ae1db98e035974677ea1a8420dc96025052",
    ),
    (
        "host/hle_net.c",
        "65fe103de7483e021c48ddfaf2be9d20206d2ca68f4f76b7b9321c3bb3b81691",
    ),
    (
        "host/hle_movie_yuv.h",
        "088a5f25d4c3b48093a1e7ba6074e5cf403646ed1f8855a001969a436a553c90",
    ),
    (
        "host/hle_movie.c",
        "f921c590e3f21a392ed2ed55585cdc99dc7b9b5aec3acd1605c91598de5b17c6",
    ),
    (
        "host/hle_jit.c",
        "89c83148a0aa8c8970a33918cd12612cac86be3f17d1207554781854aee52243",
    ),
    (
        "host/hle_codec_video.c",
        "b5bd11dacfba64746ee299339fd5e1731427cd688fb69bff91053708061fed38",
    ),
    (
        "host/hle_audren.c",
        "6ec76b6b1695782c92e511042b139b9243406d8f2810a4a1466febd6927a5779",
    ),
    (
        "host/haptics_apple.m",
        "1e842919b7b40f7c54da1d7cf76235e672824563ff5a1c096bb2fc16357a336c",
    ),
    (
        "host/haptics_apple.h",
        "5558b3022d5e63f0535950583eff34e5b12b8d6f259d61bc93d04307e0facf35",
    ),
    (
        "host/crash.c",
        "ade3c45beaad3e6effd1f9d3d885b1f6f6e12bf420f92e61c4cb3afe0bb89178",
    ),
    (
        "gfx/nvn/nvn_dirty.h",
        "2182eb6452e0bbb2bac7239f3998222323096d919e589b1a09347b5bd024adce",
    ),
    (
        "gfx/nvn/nvn_dirty.c",
        "911b9ccf0f367062e2f9889f80c1df3cef6a17fd3f7926804ab3fbfaaf368300",
    ),
    (
        "host/web_apple.m",
        "5f21484c377f06102277510a41e2942e290b7583afbee8c27d8a2404ef67772f",
    ),
    (
        "host/hle_sdk16.c",
        "1b4e0fccdd75814ded7e90b14c8f28f7170018f69e0ed67544cebbf290aeec53",
    ),
    (
        "host/hle_movie_avc.h",
        "616d493f1a3276cdbc7670c515b428e2cff566b9b2716d11a95827e092ef9350",
    ),
    (
        "host/hle_movie_avc.c",
        "11ffd4298fea0f49da8aea6d56dc1b78b86eaa438f159755ba01bf2a28fef006",
    ),
    (
        "host/hle_codec.c",
        "ff3ff0d929f26bb4ba74a49f1bfe0284133353d2256417c43c3bfdc7a3291373",
    ),
    (
        "host/hle_audren_sv.c",
        "16f007ca66f2b5d6477518642118fb0825d5eade24580e7dfef4f7651c7dfd82",
    ),
    (
        "gfx/vk/vk_spirv.cpp",
        "2241e3c0d717bdf2e289d9857db91036f525176e9b746484aba0e0a8ca5836d5",
    ),
    (
        "third_party/dav1d/include/dav1d/picture.h",
        "66680595e5c6686395073ce55a5dc123369daa7d2f2a0c6df9a13ce8cfb57e17",
    ),
    (
        "third_party/dav1d/include/dav1d/headers.h",
        "3349f02ca7ebc5a09d9a623f83b820769903f86313638a9277b930cdd8071fe8",
    ),
    (
        "third_party/dav1d/include/dav1d/dav1d.h",
        "dbc211a0f5480d8c38877dc18380fbd7cd6bb8375ac49a599e0c6e5f5e3ae15e",
    ),
    (
        "third_party/dav1d/include/dav1d/data.h",
        "283e79ba35c3f90083d68f729a82a3d3625945c0776de5e87b4c081f0296a529",
    ),
    (
        "third_party/dav1d/include/dav1d/common.h",
        "ad1524155895b430df57b1b418564995999af8c1712fadd3b9708c3672413937",
    ),
    (
        "host/ssl_backend.h",
        "c1ad1a4ced093168f8078b3ab1485269ba11a1b7dede2cfcc841b684da72f974",
    ),
    (
        "host/hle_uemalloc.c",
        "74a1d95bfbac5e8689f1aad78635f73c1747ce33bd8a092b77dc23223247671b",
    ),
    (
        "host/hle_ssl.c",
        "177d995abda8ee950d52c77a1d25710e78bce5c9ad6efbf36054699f88be2443",
    ),
    (
        "host/hle_ro.c",
        "fbfe9cc5bb45ee329a8996192ad9267a1247e08877c4621e256f6e0b8280fb3d",
    ),
    (
        "host/hle_oodle.c",
        "7484bdb56a68d89e20749a3828366f5cb3c9443768af87b6af86e28500e7de43",
    ),
    (
        "host/hle_net_resolve.c",
        "acd32e22178dbb7f3ef4d1936ae9f20b1308c4ea2306c71687f2629e995617b9",
    ),
    (
        "host/hle_movie_vt.h",
        "8996b8f091ce93505d96c8a0258aafb4bac7bee562eaa96878841364e5246743",
    ),
    (
        "host/hle_movie_av1.h",
        "c7c50b5aecbf7b9b5ea5076db79746856d3f30a36ad4f53d655335c555f70b39",
    ),
    (
        "host/hle_movie_av1.c",
        "639cb45de7d5def32804981c8f7d8baebe0656b6fb806dc2e003f007eb6155a2",
    ),
    (
        "host/hle_misc.c",
        "1112755f6002ab657ce8d370e4fcc489743d21b752ddebc0ce959b944dfd6b29",
    ),
    (
        "host/hle_fpslock.c",
        "7dfc120d4dd81ef16121dee6f2c7709033e20ea312a98943d52b6a7ee9740661",
    ),
    (
        "host/hle_oe.c",
        "b68649881255ef56427571bc2326deaf581afbef87e7568b2be3212218ca60eb",
    ),
    (
        "host/hle_exl.c",
        "6e154778b3c04fbe9e7f89bcbea7114224d1c3c4f39789ab65a62a5279cc548a",
    ),
    (
        "host/hle_count.c",
        "1f262f075d651eb420e4daf9c27a2fdffe2b819576e10080a7e57302d8aac5a4",
    ),
    (
        "host/hle_cheats.c",
        "617afd2ddf74769f693b9130acde6d4c9b11fa2cb22b45fa2d569b78c28c655d",
    ),
    (
        "host/code_write.h",
        "7fe0e19547ca18bca200a272eaa7a2f4bc8f64ef0587e6c256624d074f52a274",
    ),
    (
        "gfx/nvn/nvn_refl.m",
        "c3d804d6bc9a5fae85529d741900f0c9867178dd553480b032bdcb6a61fc485f",
    ),
    (
        "gfx/nvn/nvn_refl.h",
        "da8e7f77aba7fa0f42f309239fd0b03a46915438eaab2cf1b1b216fb20328235",
    ),
    (
        "gfx/nvn/dmsh_abi.h",
        "6c5f6c080ad692d18095d082efc2e6ec8a8428b59cbca7107f5b92bb81afb5a4",
    ),
    (
        "host/hle.c",
        "d11b1c7aa295d2b04dcc0db7c5384c52c5edd74dd01c79571b90ce9ba8bef838",
    ),
    (
        "host/hle_lifecycle.c",
        "1e4fbb42bf119ea09aee5737b1a2012bfa38b747ee47a252db9a519b08d97418",
    ),
    (
        "host/hle_os.c",
        "008e61831fbfb0b3329928a0ffa77bbbccec3b43b378a1969ea0f79199d33287",
    ),
    (
        "gfx/hle_vi.c",
        "668e6ba5c0f5893e15c4a0b70ad720fc91ab5c566f38ba8135ff247d716e1457",
    ),
    (
        "host/hle_time.c",
        "e9e04afd7e9c4be7451df037675674aa19ca42b8345c7d373f65d13fbb9eb4b1",
    ),
    (
        "host/hle_uecvar.c",
        "67e174fff3c0b4da80011290661fad273b30a6cfe83884bfc70b4782c9727ba5",
    ),
    (
        "host/hle_album.c",
        "d21329ee7fbdace9c92f472d3e3894d7076de8e8858e757dfe91fea843d8a60c",
    ),
    (
        "host/hle_mii.c",
        "3b23a23c80ebd28ca986287a67b0208f712d8dfee01b4691f80cbc3bbeba1e58",
    ),
    (
        "host/hle_swkbd.c",
        "9c0a216e573e8cd8cbaa2fd7f2e234af7dbf505a9c86b01c9110d13fc8b1ff78",
    ),
    (
        "host/hle_web.c",
        "8bb1470dff8d07f70cc4820495d020dd696a13da458d139f8a89a1c8d0a7f445",
    ),
    (
        "host/main.c",
        "0bdb3cf3517f177c905a95e758a88577dc877091d66ff5c31623277d18db0ba1",
    ),
    (
        "host/hle_account.c",
        "bf753190e91ed102fb4241a4a684ef94e9108ab82cf004ee472fcaf1a40fa339",
    ),
    (
        "host/hle_fdstat.c",
        "498196023b174a809c43fd9fa46e68d74358dfd6596ff6db6ad0214c047bae14",
    ),
    (
        "host/hle_friends.c",
        "0c358e6f9ba785847bdebb04db4502aea4fad5a3ca3fc6478556f001bdacf94f",
    ),
    (
        "host/hle_glslc.c",
        "5d3e7e91bdd5b2ab381c370f2120a6b11c9ee5ca03e4c82504629002059b1f10",
    ),
    (
        "host/hle_mods.c",
        "ce69c210b1477dca5105a433897aa802f7151714c543cc9676bd584e3ac458b4",
    ),
    (
        "host/hle_offline.c",
        "8ad8a950fb45597d11d598ae4bc9782d392033df8d588c99298ac706b86459c8",
    ),
    (
        "host/hle_table.c",
        "4794c421197a32a3d46e7416e31282186106c63894cb94230efd8f537a45dc1d",
    ),
    (
        "gfx/nvn/dmsh_chain.c",
        "fe2bc9ce09dcdba4cc82d511fb90dc0fb69bd70a241eaec5066218956c02d1c4",
    ),
    (
        "gfx/nvn/dmsh_chain.h",
        "5fdb6a5c05e5f6bc16c351d87e5b1cd8d019c93143dbc5424356051ad2a84803",
    ),
    (
        "host/net_socket.h",
        "76a18ceae537951cb56d44f06e8e458b7be8c21b99f6f2fc9122795af831b621",
    ),
    (
        "host/hle_net.h",
        "998148a739af5fb9c9abef953f067efbb1ee5b8ae3165d1f772ae511f35a736b",
    ),
    (
        "host/hle_sf.c",
        "8ebb5e5361f2efb53aff295d353089f45c20cb063014c8be3424de158e63de72",
    ),
    (
        "host/hle_irs.c",
        "25b280d3ea63dc85074ff31e323c2634a4b674f19d1b1f4bca54e06a5b7d2e3f",
    ),
    (
        "host/hle_hid_sv.c",
        "17c12ebae57ab0f8c8dc42862342b47d6058c1a008b98860ed5d96f159de0c1b",
    ),
    (
        "host/hle_bt_sv.c",
        "63c04b38bb70d2d3634c0133033b11cf17f2f8ab1b960005f9f692ec6413a6a3",
    ),
    (
        "host/hle_touch.c",
        "4f6116f578aa83efc8dbba962f17462eae32d8fd1b1308607d66558324818893",
    ),
    (
        "host/front.h",
        "1b35c08143694c74cec11d916f85213107e2e335ad3f81ac96f2a8611bfe906f",
    ),
    (
        "host/hle_guestthread.c",
        "ae962f1e9fd79472980c15c5c6bb68765addc84fc62d32d81ac1dcffb0d71e9d",
    ),
    (
        "host/arm32.h",
        "95a14435392aa528f0dc33ebdfcb305c751dbb36567368aa5a34322341159bd3",
    ),
    (
        "host/hle_arm32.c",
        "b79f2a948e8240e5f0393d12b17dab318a26c656c8aaa99594f8bd67c9c4f6b4",
    ),
    (
        "host/hle_err.c",
        "9276b02672a9a58638c8f14bc11198cac01875ecb70b264cdae5320682b17248",
    ),
    (
        "host/hle_sdkinit.c",
        "0831daee533dc23a322c61a3ad9b2a9f3f97442bf63013c79ad01da332357779",
    ),
    (
        "host/hle_stack_alloc.c",
        "bdac70f4a4648cd050ec99567c8d9933e5ab007fb9819111f66ff49f41895f30",
    ),
    (
        "host/hle_bigstack.c",
        "d019fb40439c53145c3f36db6aa03e4e529aedeb674a62026be95f77b9aea2f2",
    ),
    (
        "gfx/hle_nv.c",
        "d97120849563d68fe6609e75668a679b0d7b13cfda2493e8b34c404f71fc7f41",
    ),
    (
        "host/hle_nvdrv.c",
        "a3dee3d64ffeb1cd9335e2c0fb50d8a7b0d4aecafb758993b24b1aa552aa7dd2",
    ),
    (
        "host/hle.h",
        "312dd610f13f06a8cb0e5dca54ba7fbf72297d27862d7e7e869b7a2ee719fdb3",
    ),
    (
        "host/registration.h",
        "41414bfd8a7b6005d5d4db3c7720c72a5bf7b08206e0a6d0b8a0adb1a0745a2e",
    ),
    (
        "host/thread.c",
        "253a957919a811a3bd917f8510174367cd2a7a5cdfe426f9f79898b187049d09",
    ),
    (
        "host/entry.S",
        "2e1327750cdf6e24feea4a6b3a52040279d6813b23d7a2b707ca85377f756cd0",
    ),
    (
        "host/hle_account_users.c",
        "60940b960f0134acec5724f6606960e26d3fb554db03459a2f7d10efa41cc4f2",
    ),
    (
        "host/account_users.h",
        "780c73b1e89e7ce91e58c85059f584f2022ba264d4dc59133c5c85a34600e107",
    ),
    (
        "host/memstat.m",
        "cf474c6a1b9c2a2d6994e3791badff72c97565659fa957a9e962d44409fac1ef",
    ),
    (
        "host/dm.h",
        "90efc845b4086ec77a07a6e8799882953a57f4e1dd3bffb3a9710047429d7ce0",
    ),
    (
        "host/hle_haptics.c",
        "8808df05fd4c211eae5ac56c7a016df0f413bc8272d44d721a43052678618ce3",
    ),
    (
        "host/hle_haptics.h",
        "42f74969d8dcd0113fd34218d251b4b3b6326bba9160fc8d3b6064bb1c4a2070",
    ),
    (
        "host/dm_input.h",
        "e4af2b61cd57a52f36b2f647df6d1aebb385a792b3d89eeb7fca118ff2087f1b",
    ),
    (
        "gfx/nvn/nvn_capture.c",
        "84d908008dfeae1bc84f8a6711279fdaad0a1134648c649e7a28a3d6c8d228ed",
    ),
    (
        "gfx/nvn/nvn_capture.h",
        "12d11ecf5aafd233b47bf441f95dfb046119504cec914b98ccfc3e69e1600a5c",
    ),
    (
        "gfx/nvn/nvn_obj.h",
        "3d284ca8cf516bf55c38adc81fe2491b5c0acd344df76472a76cad5d96356db9",
    ),
    (
        "gfx/nvn/nvn_accel.h",
        "4301609b9ba62b4d13819076be7d8700643dfc04ca44e54cf6defdc3b86bc389",
    ),
    (
        "gfx/nvn/nvn_raytrace.h",
        "d7775219accedf35ba836bc99f48dde100cf8b204b2fba68c4f223cbdfe0839d",
    ),
    (
        "host/sysprof.m",
        "665ebe157bd77c2f46d9a05a8e38128707621107941baf3a25f9a563648d6ed0",
    ),
    (
        "host/sysprof.h",
        "2ac4a128bc976950470ec93640507e6e512cdb54c9b0edc29567cd4b2c12dc2b",
    ),
    (
        "host/audio_input.c",
        "c8df2fe973b949694fae149c869de8392cb74840e91902d4d96854be1f61b859",
    ),
    (
        "gfx/nvn/msl_mount.c",
        "6d6c932279247686efafb7d7dc86dd193e46ea36ce200526d7fad228321c9cf0",
    ),
    (
        "gfx/nvn/msl_image.h",
        "f108e556b37d2a1ecdbae330f6fc3cda0964e48311a87f4188d57bed2450a9aa",
    ),
    (
        "gfx/msl_mount.h",
        "39c53a3d4ed62f426cb31c464eb0a0ff7db00b32c1e0a68663c1d920e3998288",
    ),
    (
        "host/game_profile.c",
        "5d9e718b206aceaaf1e6993de0c4be2a01be9b092e5084c8350c753dd599719b",
    ),
    (
        "host/game_profile.h",
        "e8a9d7d96e71129c6966e269c65db467492185a6c9e7a1da5276fab7b4554f5d",
    ),
    (
        "host/save_sync_apple.m",
        "4939298f8cd047510f2a97be722959bacc41ec08332aa8f9a8e0d5fa3b2419db",
    ),
    (
        "host/audio_input_mac.m",
        "0d107271e53e1307cd1e716ec7633887829ca543fa0c9ce570b3523aa3a294a8",
    ),
    (
        "host/audio_input_dualsense_mac.m",
        "b47af78dc214df8e0da5314d046cf0e1577d7f4ec0be1433c4b4129eb74d8108",
    ),
    (
        "host/audio_input.h",
        "492d6bde44b6e4c475cd5c205dcae959f7c4a10ac57a8e2fc00f2ee1a5c5828c",
    ),
    (
        "host/audio_input_dualsense.h",
        "de215abe331152be3e0cd5527858aeb72dfe48bcf640d4c9ac6e649e15db88bb",
    ),
    (
        "gfx/nvn/nvn_gpuarchiver.h",
        "cd051c0da4178f68ca48950ccca015c3277d216274b80b77c78223f32e91701a",
    ),
    (
        "gfx/nvn/nvn_gpuarchiver.m",
        "5d89523062c315b6cc251fb46245b6b8e7f6ea4e21339ea3447ce8c6c4dee9a3",
    ),
    (
        "gfx/tex/nvn_deswizzle_gpu.h",
        "f28e0c2adf61aed17401e6f2b566c48c7d6e081ea29513a7dc16dd93f78da319",
    ),
    (
        "host/dualsense_mic_mac.c",
        "dcf77e7483c2f24ab84e17f435657131e16196e230c6096888e84611b51d14d9",
    ),
    (
        "host/dualsense_mic.h",
        "e1e195d4d884410439522bab90c96876f16bea4db7a568fe4eaabd3e1a99ebb4",
    ),
    (
        "host/session_events.c",
        "75016daf66ffe34fd4d2ca1ddcce19f59ad97ef9e5940a058a7a41b8891cf65f",
    ),
    (
        "host/session_events.h",
        "82db04fb8c85a0eac88572c09ffd7a813ad209116547b8ec55d0bb98fd6a9bfb",
    ),
    (
        "gfx/nvn/host_msl.h",
        "901360ea51b12bbceabcae5fae23fb1ba1920fbc795bad36d456b6bf8e733103",
    ),
    (
        "gfx/nvn/host_msl.m",
        "7838a2bb0096e8597fd3b07714c0d582c9381fb9a6663d836063bbafd67f84ac",
    ),
    (
        "gfx/nvn/nvn_arch_trim.c",
        "5caa8f846066c6f4dfa68c56c47c0ac55f55d24e2a4576db38e81f139d7c3bdc",
    ),
    (
        "gfx/tex/nvn_fmt_mtl.c",
        "3da6ccc395bfab3c652db10b86a5d7c3b22a8ccc55f734096ad7427cc0784b1d",
    ),
    (
        "gfx/tex/nvn_deswizzle_gpu.m",
        "20c46528eac446e577bae50158afa397d1db14e1c72426e2b7991af7fac76b7a",
    ),
    (
        "host/Makefile",
        "686511b26914560abd7d32b6608474d1d991047861240275146e1a0b953bbe17",
    ),
    (
        "host/romfs_image.h",
        "ecdf8f4f307f5884bce58aec9d4bcc4d859a8b690eb98816fb3382f7b2fa9333",
    ),
    (
        "host/front_mac_present.h",
        "d58f7f576aef0348f978134c8697bc4232d7f39528170004bdb3294c89d8157d",
    ),
    (
        "host/motion_fusion.h",
        "caac0cc3a56ed28118fff165f2eb21ae266adf3ef1d7c99a7ff4134af22cb233",
    ),
    (
        "host/stick_deadzone.h",
        "3351f67e2a6f225d3347e26c19ec65456201488c72d94139bd206a5073dbe454",
    ),
    (
        "gfx/nvn/nvn_tex.c",
        "19d90322b16101858887a908586aee01369c966dfc3edb95e36a135ea167b3cd",
    ),
    (
        "gfx/tex/nvn_deswizzle.c",
        "58dea01b1f308ead23a72fca24af3a9cb07649cc414f83420ae720bf8b02cf02",
    ),
];
fn replace(text: &mut String, old: &str, new: &str) -> Result<()> {
    ensure!(
        text.matches(old).count() == 1,
        "Expected one match for {old}"
    );
    *text = text.replacen(old, new, 1);
    Ok(())
}

fn redirect(path: &Path, names: &[&str], suffix: &str) -> Result<()> {
    let mut text = fs::read_to_string(path)?;
    for name in names {
        let re = Regex::new(&format!(
            r"(?m)^static inline ([^\n{{]*?\b{name}\([^\n{{]*\)) \{{"
        ))?;
        let captures = re
            .captures(&text)
            .with_context(|| format!("Missing {name}"))?;
        let m = captures.get(0).unwrap();
        let mut depth = 1;
        let end = text.as_bytes()[m.end()..]
            .iter()
            .position(|c| {
                match c {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                depth == 0
            })
            .context("Unclosed inline function")?;
        text.replace_range(
            m.start()..m.end() + end + 1,
            &format!("extern {};", &captures[1]),
        );
    }
    text.push_str(suffix);
    fs::write(path, text)?;
    Ok(())
}
type Adapter = fn(&mut String) -> Result<()>;
const DRIVER_STAGES: &[(&str, Adapter)] = &[
    ("shader_keys", shader_keys::adapt),
    ("versions", versions::adapt),
    ("languages", languages::adapt),
    ("profile_writer", profile_writer::adapt),
    ("mac_driver", mac_driver::adapt),
    ("existing_build", existing_build::adapt),
    ("nacp_meta", nacp_meta::adapt),
    ("derive", derive::adapt),
    ("fingerprints", fingerprints::adapt),
    ("module_plan", module_plan::adapt),
    ("mac_manifest", mac_manifest::adapt),
    ("shader_rows", shader_rows::adapt),
    ("seen_shaders", seen_shaders::adapt),
    ("shader_cache", shader_cache::adapt),
    ("gpu_architecture", pso::adapt_driver),
    ("rewrite_plan", rewrite_plan::adapt),
    ("driver_modules", driver_modules::adapt),
    ("build_space", build_space::adapt),
    ("build_scheduler", build_scheduler::adapt),
    ("profile_programs", profile_programs::adapt),
    ("dump_versions", dump_adapter::adapt),
    ("build_reuse", build_reuse::adapt),
    ("shader_chain", shader::adapt_driver),
    ("build_inputs", build_inputs::adapt),
    ("container_inventory", container_inventory::adapt),
    ("image_reuse", image_reuse::adapt),
    ("clear_storage", clear_storage::adapt),
    ("mac_inputs", mac_inputs::adapt),
    ("tool_probe", tool_probe::adapt),
    ("profile_lookup", profile_lookup::adapt),
    ("capture_plan", capture_plan::adapt),
    ("build_plan", build_plan::adapt),
    ("driver_build", driver_build::adapt),
    ("driver_progress", driver_progress::adapt),
    ("driver_lib", driver_lib::adapt),
    ("driver_stages", driver_stages::adapt),
    ("driver_app", driver_app::adapt),
    ("driver_cli", driver_cli::adapt),
    ("driver_main", driver_main::adapt),
    ("driver_romfs", driver_romfs::adapt),
    ("driver_split", driver_split::adapt),
    ("driver_chain", driver_chain::adapt),
    ("driver_external", driver_external::adapt),
    ("driver_fingerprint", driver_fingerprint::adapt),
    ("driver_layers", driver_layers::adapt),
    ("driver_regions", driver_regions::adapt),
    ("driver_reports", driver_reports::adapt),
    ("driver_survey", driver_survey::adapt),
];

fn prepare_driver(entry: &Path) -> Result<String> {
    let mut driver = pinned(
        entry,
        "eec1e259d8a906c51bd3fcb8f53c337b89c80c56f189e93aa250213c6008721d",
    )?;
    for (from, to, body) in [
        (
            "def survey_dump(",
            "\ndef survey_nup(",
            r#"# Resolve the installed Rust executable once. A verifier's source location
# can change while examining the inputs of a cached shader split.
_FEO_PACK = Path(__file__).resolve().parents[1] / 'dm/mac/feo-pack'


def _feo_pack(mode, *args):
    return _feo_command(_FEO_PACK, mode, *args)


def _feo_command(tool, mode, *args):
    cmd = [tool, mode, *args]
    try:
        proc = subprocess.run(cmd, capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e: raise BuildError(str(e)) from e
    if proc.returncode: raise BuildError(proc.stderr.strip().removeprefix('Error: ') or f'{mode} failed')
    return proc.stdout.strip()


def survey_dump(src, out, under=None, siblings=None):
    args = [src, out, under if under is not None else '-']
    for idx, root in sorted((siblings or {}).items()): args.extend([str(idx), root])
    count = _feo_pack('dump-survey', *args)
    if not count.isdecimal(): raise BuildError('Invalid dump survey result')
    return int(count)

"#,
        ),
        (
            "def _parse_formats_stamp(",
            "\ndef scan_dump(",
            r#"def check_formats(dirs):
    for version, folder in dirs.items():
        for img in [folder / 'RomFS.img', *sorted((folder / pack_nup.PROGRAMS).glob('*.img'))]:
            ver = f'{version} program {img.stem}' if img.parent.name == pack_nup.PROGRAMS else version
            cmd = [_FEO_PACK, 'check-formats', img, '--progress']
            started = False
            try:
                with subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, encoding='utf-8', errors='replace') as proc:
                    result, error = None, ''
                    for line in proc.stdout:
                        try: row = json.loads(line)
                        except ValueError:
                            error = line.strip()
                            continue
                        if isinstance(row, list):
                            if not started:
                                PROG.add(1); PROG.stage(f'check {ver} files', step='reading file heads', unit='files')
                                started = True
                            PROG.set(done=row[0], total=row[1])
                        else: result = row
                    if proc.wait(): raise BuildError(error.removeprefix('Error: ') or 'Format scan failed')
                count, bad = result['count'], result['bad']
                if started == result['reused']: raise BuildError('Invalid format scan progress')
            except (BuildError, OSError, KeyError, ValueError, TypeError, IndexError) as e:
                if started: PROG.end(ok=False)
                raise BuildError(f'{ver}: {e}') from e
            if started: PROG.end(f'{count} damaged' if count else 'ok')
            if not count: continue
            rows = '\n'.join(f'  {p} ({size:,} bytes, starts {head or "(nothing)"})' for p, size, head in bad)
            if count > len(bad): rows += f'\n  … {count - len(bad)} more'
            msg = f'{ver}: {count} file(s) whose bytes do not start as their names promise (a .zs file that is not a zstd stream), so the game files are damaged:\n{rows}'
            if not ALLOW_DAMAGED: raise BuildError(f'{msg}\nPack again from a good copy of the game (--allow-damaged packs these files as they are)')
            say(f'[RED] {msg}\npacked as they are (--allow-damaged)')

"#,
        ),
        ("def prewarm_text(", "\ndef registered_display(", ""),
        (
            "    def add_title_list(p):",
            "    def copy_in(keep):",
            r#"    def add_title_list(p):
        for warning in _feo_pack('prewarm', g.manifest(), p, f'{app:016X}', pdir).splitlines():
            say(warning)
"#,
        ),
    ] {
        let start = driver
            .find(from)
            .with_context(|| format!("Missing {from}"))?;
        let end = start
            + driver[start..]
                .find(to)
                .with_context(|| format!("Missing {to}"))?;
        driver.replace_range(start..end, body);
    }
    // Reuse the Rust folder index for program lookups and add-on ownership.
    // The profile resolver still decides which edition to present by default.
    replace(
        &mut driver,
        "        app, vers, dlc = pack_dump.scan(dump)\n        progs = pack_dump.programs(dump)",
        "        app, vers, dlc, base, aoc_base, progs, ids = pack_dump.inventory(dump)",
    )?;
    for line in [
        "            _, aoc_base = pack_dump.identities(dump, app, vers)\n",
        "        _, aoc_base = pack_dump.identities(dump, app, vers)\n",
        "        base = pack_dump.base_of(dump)\n",
    ] {
        replace(&mut driver, line, "")?;
    }
    replace(
        &mut driver,
        "for i, p in sorted(progs.items()) if pack_dump.program_id(p / 'exefs/main.npdm') == first",
        "for i in sorted(ids) if ids[i] == first",
    )?;
    let program = "pack_dump.program_id(progs[sel] / 'exefs/main.npdm')";
    ensure!(driver.matches(program).count() == 2, "Missing edition IDs");
    driver = driver.replace(program, "ids[sel]");
    let survey = driver
        .find("def survey_nup(")
        .context("Missing NUP survey")?;
    let start = survey
        + driver[survey..]
            .find("    rows, seen =")
            .context("Missing NUP survey walk")?;
    let end = start
        + driver[start..]
            .find("\ndef check_aarch64(")
            .context("Missing NUP survey boundary")?;
    driver.replace_range(
        start..end,
        r#"    try:
        count = pack_nup.survey(n, k, base, out)
        pack_nup.control(k, out, pack_nup.app_package(n) if base is None else base, say=say)
        return count
    except pack_nup.Error as e: raise BuildError(str(e)) from e

"#,
    );
    // The validated per-machine host is independent of the game profile.
    let start = driver
        .find("\nHOST_DIRS = ")
        .context("Missing host inventory")?;
    let end = driver[start..]
        .find("\ndef boot_mac(")
        .context("Missing host boundary")?
        + start;
    driver.replace_range(
        start..end,
        r#"
def build_mac_host(repo, out, env, logs, g):
    run([repo / 'dm/mac/feo-pack', 'host', g.id, out], logs / 'mac_host_build.log', env=env)
    return out

"#,
    );
    replace(
        &mut driver,
        "run([py, repo / 'dm/games/settings.py', g.id, patched, control or game / 'control.nacp', settings,",
        "run([repo / 'dm/mac/feo-pack', 'settings', repo / 'dm/games/settings.tsv', g.dir / 'game.tsv', host.with_name('game_profile.tsv'), patched, control or game / 'control.nacp', settings,",
    )?;
    // The last step now invokes the native packer directly.
    replace(
        &mut driver,
        "cmd = [py, repo / 'dm/mac/pack_app.py', out,",
        "cmd = [repo / 'dm/mac/feo-pack', out,",
    )?;
    replace(
        &mut driver,
        "nacp.version_data(nup_base.meta().get(pack_nup.T_NACP, b''))",
        "pack_nup.package_version(nup_base)",
    )?;
    replace(
        &mut driver,
        "except (BuildError, nso.Error, pack_nup.Error) as e:",
        "except (BuildError, nso.Error, pack_nup.Error, pack_dump.Error) as e:",
    )?;
    replace(
        &mut driver,
        "            rmtree(work / stale)",
        "            if stale == 'aoc' and fam.get('dump'): pack_dump.pack_dlc(app, {}, work / 'aoc')\n            else: rmtree(work / stale)",
    )?;
    // Work on one in-memory script. Earlier stages establish the Mac ABI
    // that later ones consume. Never publish a partially adapted driver.
    for (stage, adapt) in DRIVER_STAGES {
        adapt(&mut driver).with_context(|| format!("Preparing Mac build stage {stage}"))?;
    }
    // Invalidate table promotion proofs if the Rust comparator changes.
    let rows = hash(include_bytes!("../../packer/src/shader_rows.rs"));
    driver.push_str(&format!("\n# feo shader tables {rows}\n"));
    Ok(driver)
}

#[test]
#[ignore = "requires the pinned checkout and Python 3.14"]
fn compose_mac_driver() -> Result<()> {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine/scripts/build_ipa_from_nsp.py");
    let driver = prepare_driver(&path)?;
    let dir = tempfile::tempdir()?;
    let entry = dir.path().join("build.py");
    fs::write(&entry, driver)?;
    run(Command::new("python3.14")
        .args(["-I", "-m", "py_compile"])
        .arg(entry))
}

fn patch_packer(tree: &Path) -> Result<()> {
    dump_adapter::apply(tree)?;
    let path = tree.join("scripts/pack_nup.py");
    let mut package = pinned(
        &path,
        "a929bc4cd6a3035ecbb6019a81960ef272beba75178af58cd0d0f98daadf6839",
    )?;
    // The driver retains Package objects for downstream callers. Rust selects
    // the layout from the original inputs, checking their table digests each
    // time. Map positions back to those objects without copying game data.
    for (from, to, body) in [
        (
            "class Sink:",
            "\ndef program_id(",
            r#"def verify(n, say=print):
    import subprocess
    cmd = [Path(__file__).resolve().parents[1] / 'dm/mac/feo-pack', 'nup-verify', n.path, n.toc_sha.hex()]
    try:
        with subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, encoding='utf-8', errors='replace') as proc:
            last = ''
            for line in proc.stdout:
                last = line.rstrip('\n')
                if not last.isdecimal(): say(last)
            if proc.wait() or not last.isdecimal(): raise Error(f'{n.path}: NUP verification failed')
            return int(last)
    except OSError as e: raise Error(str(e)) from e

"#,
        ),
        (
            "def nacp_ids(k):",
            "\ndef sibling_romfs(",
            r#"def scan(n, program=None):
    args = []
    for source in getattr(n, 'nups', (n,)):
        args.extend([source.path, source.toc_sha.hex()])
    result = _feo_run('nup-scan', '-' if program is None else str(program), args)
    def package(i): return None if i is None else n.packages[i]
    def mapping(items): return {key: package(i) for key, i in items}
    layout = {idx: (pid, package(base), mapping(versions))
              for idx, pid, base, versions in result['programs']}
    for i, partial, under in result['updates']:
        n.packages[i].partial, n.packages[i].under = partial, package(under)
    app, base, versions = layout.pop(result['selected'])
    n.application, n.aoc_base = result['application'], result['aoc_base']
    n.siblings, n.multi_program = layout, result['multi_program']
    return app, base, versions, mapping(result['dlc'])

"#,
        ),
        (
            "def romfs_bytes(n, k, base):",
            "\ndef require_code(k):",
            r#"def _feo_run(mode, dst, args):
    import json, subprocess
    cmd = [Path(__file__).resolve().parents[1] / 'dm/mac/feo-pack', mode, dst, *args]
    try:
        result = subprocess.run(cmd, capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e:
        raise Error(str(e)) from e
    value = result.stdout.strip()
    if result.returncode: raise Error(result.stderr.strip().removeprefix('Error: ') or f'{mode} failed')
    if mode in ('nup-scan', 'nup-control', 'nup-label'):
        try: return json.loads(value)
        except ValueError as e: raise Error(f'Invalid {mode} result') from e
    if mode in ('nup-size', 'nup-survey') and value.isdecimal(): return int(value)
    if value not in ('packed', 'kept', 'verified'): raise Error(f'Invalid {mode} result')
    return value

def _feo_unpack(mode, dst, ks, siblings=None, *, expected=None):
    groups, args = [('-', ks)], []
    if siblings is not None: groups.extend(siblings.items())
    for scope, layers in groups:
        for k in layers:
            args.extend([k.nup.path, str(k.index), '1' if k.partial else '0', k.nup.toc_sha.hex()])
            if siblings is not None: args.append(str(scope))
    if expected is not None: args.append(str(expected))
    return _feo_run(mode, dst, args)

def romfs_bytes(n, k, base):
    return _feo_unpack('nup-size', '-', romfs_of(k, base), sibling_romfs(n, k))

def survey(n, k, base, dst):
    return _feo_unpack('nup-survey', dst, romfs_of(k, base), sibling_romfs(n, k))
"#,
        ),
        (
            "def exefs(k, dst):",
            "\ndef display_label(k):",
            r#"def exefs(k, dst, expected=None):
    _feo_unpack('nup-exefs', dst, [k], expected=expected)

def pack(ks, img, say=print, step=lambda s: None):
    step('checking the image' if img.is_file() else 'unpacking')
    return _feo_unpack('nup-romfs', img, ks)
"#,
        ),
        (
            "def icon_of(meta):",
            "\ndef romfs_of(k, base):",
            r#"def control(k, out, fallback=None, base=None, *, say=print):
    sources = {'fallback': fallback, 'selected': k, 'base': base}
    args = []
    for role, src in sources.items():
        if src is not None and (role == 'selected' or src is not k):
            args.extend([role, src.nup.path, str(src.index), src.nup.toc_sha.hex()])
    report = _feo_run('nup-control', out, args)
    for role, src in sources.items():
        if role in report and say is not None and not src._meta_reported:
            for msg in report[role]: say(f'{src.name}: {msg}')
            src._meta_reported = True

"#,
        ),
        (
            "def pack_dlc(n, app, dlc, aoc, say=print):",
            "\ndef main():",
            r#"def pack_dlc(n, app, dlc, aoc, say=print):
    args = [str(n.aoc_base if n.aoc_base is not None else app + 0x1000)]
    groups = {}
    for k in dlc.values():
        groups.setdefault(k.nup, []).append(str(k.index))
    for source, indexes in groups.items():
        args.extend([source.path, source.toc_sha.hex(), ','.join(indexes)])
    _feo_run('nup-dlc', aoc, args)
"#,
        ),
    ] {
        let start = package.find(from).context("Missing NUP entry")?;
        let end = start + package[start..].find(to).context("Missing NUP boundary")?;
        package.replace_range(start..end, body);
    }
    // Validate the selected program with a bounded NPDM reader inside the
    // same Rust operation that publishes ExeFS, including on cache hits.
    replace(
        &mut package,
        "    npdm = require_code(k)\n    if (pid := program_id(k.nup.read(npdm), f'{k.name} exefs/main.npdm')) != app: raise Error(f'{k.name}: program ID {pid:016X}, the base is {app:016X}')",
        "    require_code(k)",
    )?;
    let from = package
        .find("    _remove_entry(out / 'extract.key')")
        .context("Missing NSP cache marker")?;
    let to = from
        + package[from..]
            .find("    how = pack(own,")
            .context("Missing RomFS publication")?;
    package.replace_range(from..to, "    exefs(k, out / 'ExeFS', expected=app)\n");
    nup_label::adapt(&mut package)?;
    nup::adapt(&mut package)?;
    fs::write(path, package)?;
    let entry = tree.join("scripts/build_ipa_from_nsp.py");
    let driver = prepare_driver(&entry)?;
    mac_driver::tools(tree)?;
    pso::apply(tree)?;
    rewrite::apply(tree)?;
    profile_guess::apply(tree)?;
    fs::write(entry, driver)?;
    Ok(())
}

fn build_tools(tree: &Path, cpu: &str) -> Result<()> {
    let folder = tree.join("dm/mac");
    // One Cargo graph can compile the independent tools in parallel. Set
    // the CPU on dependencies as well, but keep build scripts host-native.
    const TARGET: &str = "aarch64-apple-darwin";
    let mut flags = env::var_os("CARGO_ENCODED_RUSTFLAGS").unwrap_or_else(|| {
        env::var("RUSTFLAGS")
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("\x1f")
            .into()
    });
    if !flags.is_empty() {
        flags.push("\x1f");
    }
    flags.push(format!("-Ctarget-cpu={cpu}"));
    run(Command::new("cargo")
        .env("MACOSX_DEPLOYMENT_TARGET", "26.6")
        .env("CARGO_ENCODED_RUSTFLAGS", flags)
        .args([
            "build",
            "--locked",
            "--profile",
            "runtime",
            "--target",
            TARGET,
            "--target-dir",
            "target",
            "-p",
            "feo-runner",
            "-p",
            "feo-pack",
            "-p",
            "feo-shader",
        ]))?;
    let outputs = Path::new("target").join(TARGET).join("runtime");
    for name in [
        "feo-runner",
        "feo-pack",
        "libfeo_module.dylib",
        "libfeo_shader.dylib",
    ] {
        fs::copy(outputs.join(name), folder.join(name))?;
    }
    Ok(())
}
pub fn prepare(tree: &Path, cpu: &str) -> Result<()> {
    let host = tree.join("dm/host");
    for &(file, digest) in PINS {
        pinned(&tree.join("dm").join(file), digest)?;
    }
    for unit in PARTS {
        adapt(tree, unit).with_context(|| format!("Adapting {unit}"))?;
    }
    patch_packer(tree)?;
    // The runtime tools write dm/mac, while NativeAOT builds the translator
    // in its own staging directory. Both must finish before sealing the chain.
    if cpu == "apple-m4" && std::thread::available_parallelism().is_ok_and(|n| n.get() >= 12) {
        std::thread::scope(|scope| -> Result<()> {
            let tools = scope.spawn(|| build_tools(tree, cpu));
            let translator = translator::apply(tree, cpu);
            tools
                .join()
                .map_err(|_| anyhow::anyhow!("Runtime tool build panicked"))??;
            translator
        })?;
    } else {
        build_tools(tree, cpu)?;
        translator::apply(tree, cpu)?;
    }
    shader::apply(tree)?;
    redirect(
        &host.join("front_mac_present.h"),
        &[
            "front_mac_drawable_scale",
            "front_mac_composited_mode",
            "front_mac_layer_opaque",
            "front_mac_layer_opaque_why",
            "front_mac_screen_match_mode",
            "front_mac_keep_vrr",
            "front_mac_window_top",
            "front_mac_want_fullscreen",
            "front_mac_present_queue_mode",
            "front_mac_present_queue_want",
            "front_mac_pick_screen",
        ],
        "",
    )?;
    redirect(
        &host.join("motion_fusion.h"),
        &["motion_update", "motion_rest_update", "motion_lag_add"],
        r#"
_Static_assert(sizeof(motion_map) == 32 && sizeof(motion_state) == 76 &&
               sizeof(motion_rest) == 136 && sizeof(motion_lag) == 144,
               "Unexpected controller ABI");
"#,
    )?;
    redirect(
        &host.join("stick_deadzone.h"),
        &[
            "stick_deadzone_apply_f",
            "stick_deadzone_env",
            "stick_deadzone_env_reset",
        ],
        "",
    )?;
    redirect(
        &host.join("switch2_proto.h"),
        &["s2_pad_input", "s2_pad_home", "s2_pad_capture", "s2_pad_ab"],
        r#"
_Static_assert(sizeof(s2_report)==40 && sizeof(s2_cal)==32 && sizeof(s2_dev)==128 && sizeof(s2_pad_state)==384,
               "Unexpected Switch 2 controller ABI");
"#,
    )?;
    let header = host.join("romfs_image.h");
    let mut text = fs::read_to_string(&header)?;
    for (a, b, code) in [
        (
            "    if (memcmp(f.magic,",
            "    if (out_footer) *out_footer = f;",
            r#"
    extern int feo_trailer(const void *, uint64_t, uint64_t);
    if (!feo_trailer(&f, base_end, footer_off)) { errno = EINVAL; return 0; }
"#,
        ),
        (
            "    uint64_t pool = isz",
            "    m->fd = fd;",
            r#"
    extern int feo_index(const void *, size_t, size_t, uint64_t, uint64_t *);
    errno = EINVAL;
    if (!feo_index(m->e, (size_t)isz, n, ioff, &m->damaged)) goto bad;
"#,
        ),
    ] {
        let start = text.find(a).context("Missing archive validator")?;
        let end = text[start..].find(b).context("Missing validator end")? + start;
        text.insert_str(end, "#endif\n");
        text.insert_str(start, &format!("#ifdef FEO_HOST\n{code}#else\n"));
    }
    fs::write(header, text)?;
    // Generate the Metal sources and embedded library table before rustc.
    // The Makefile also rechecks these inputs on incremental builds.
    compiler::apply(tree, cpu)?;
    run(Command::new("make")
        .args(["-s", "host_msl", "arm32_bridges"])
        .current_dir(&host))?;
    let table = host.join("gen/msl-macosx/host_msl_gen.rs");
    ensure!(
        table.symlink_metadata()?.is_file(),
        "Missing Metal library table"
    );
    // Bind the same adapted translation-chain tag used by the offline tools.
    let header = fs::read_to_string(tree.join("dm/gfx/nvn/dmsh_chain.h"))?;
    let chain = Regex::new(r#"(?m)^#define DMSH_CHAIN "([0-9a-f]{12})"$"#)?
        .captures(&header)
        .context("Missing shader translation chain")?;
    // Keep the exact JavaScript injected at document start, including both
    // bounding newlines. Only this literal enters the host from web_apple.m.
    let web_source = fs::read_to_string(host.join("web_apple.m"))?;
    let web_shim = web_source
        .split_once("static NSString *const SHIM = @R\"JS(")
        .and_then(|(_, script)| script.split_once(")JS\";"))
        .context("Missing offline web script")?
        .0;
    let lib = host.join("libfeo.a");
    run(Command::new("rustc")
        .env("FEO_MSL_TABLE", &table)
        .env("FEO_ARM32_BRIDGES", host.join("gen/arm32_bridges_gen.rs"))
        .env("FEO_SHADER_CHAIN", &chain[1])
        .env("FEO_WEB_SHIM", web_shim)
        .args([
            "--cfg",
            "feo_host_msl",
            "--edition=2024",
            "--crate-name=feo",
            "--crate-type=staticlib",
            "-Copt-level=3",
            "-Cpanic=abort",
            "-Ccodegen-units=1",
        ])
        .arg(format!("-Ctarget-cpu={cpu}"))
        .args(["native/lib.rs", "-o"])
        .arg(&lib))?;
    let archive = format!("feo-{}.a", &hash(&fs::read(&lib)?)[..24]);
    fs::rename(lib, host.join(&archive))?;
    fs::write(tree.join(".feo-library"), format!("{archive}\n"))?;
    let path = host.join("Makefile");
    let mut text = fs::read_to_string(&path)?;
    // Objective-C exceptions must be caught before they reach Rust.
    fs::write(
        host.join("haptics_guard.m"),
        include_str!("../../native/haptics_guard.m"),
    )?;
    let mut excluded = Vec::new();
    // The movie host previously included stb_vorbis directly.
    text.push_str(r#"
$(OBJ_DIR)/host/haptics_guard.m.o: HOST_CFLAGS += -fobjc-arc-exceptions
gen/vorbis/stb_vorbis.o: ../third_party/stb_vorbis/stb_vorbis.c Makefile ../mac/min_os.mk
	@mkdir -p $(dir $@)
	$(CCACHE) clang $(HOST_CFLAGS) -Wno-tautological-compare -Wno-unused-function -DSTB_VORBIS_NO_PULLDATA_API -c $< -o $@
"#);

    for &file in EXCLUDED {
        ensure!(
            file == "host/audio_input_ios.m" || PINS.iter().any(|pin| pin.0 == file),
            "Missing source pin for {file}"
        );
        excluded.push(match file.strip_prefix("host/") {
            Some(leaf) => leaf.to_owned(),
            None => format!("../{file}"),
        });
    }
    replace(
        &mut text,
        "HOST_SRC = $(SRC) $(GFX)",
        &format!(
            "HOST_SRC = $(filter-out {},$(SRC) $(GFX)) haptics_guard.m",
            excluded.join(" ")
        ),
    )?;
    replace(
        &mut text,
        "HOST_CFLAGS = $(CFLAGS)",
        &format!("HOST_CFLAGS = $(CFLAGS) -DFEO_HOST -DDM_GAME_PROFILE_IMPL -mcpu={cpu}"),
    )?;
    replace(
        &mut text,
        "HOST_CXXFLAGS = $(CFLAGS)",
        &format!("HOST_CXXFLAGS = $(CFLAGS) -DDM_GAME_PROFILE_IMPL -mcpu={cpu}"),
    )?;
    replace(
        &mut text,
        "$(UNIVERSAL_BIN): $(HOST_OBJ)",
        &format!("$(UNIVERSAL_BIN): $(HOST_OBJ) {archive} gen/vorbis/stb_vorbis.o"),
    )?;
    replace(
        &mut text,
        "-lc++ $(HOST_FRAMEWORKS)",
        &format!(
            "{archive} gen/vorbis/stb_vorbis.o {} -Wl,-e,_feo_host_main -Wl,-dead_strip -lc++ $(HOST_FRAMEWORKS)",
            required_symbols()
                .map(|(name, _)| format!("-Wl,-u,_{name}"))
                .collect::<Vec<_>>()
                .join(" ")
        ),
    )?;
    fs::write(path, text)?;
    Ok(())
}
