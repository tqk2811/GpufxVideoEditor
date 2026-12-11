# Plugin audio filter bằng WASM

Ghi thiết kế cho phép gói audio filter tự mang thuật toán xử lý âm thanh dưới dạng module WebAssembly, để thêm hiệu ứng mới mà không phải sửa editor. Người đọc: người phát triển editor, người viết gói, agent code. Liên quan: mục audio filter trong [plan-video-editor-vi.md](plan-video-editor-vi.md), [spec-package-manager-vi.md](spec-package-manager-vi.md). Code thắng tài liệu: thấy lệch thì sửa tài liệu theo code hoặc ghi backlog.

## Tóm tắt quyết định (đã chốt 2026-12-11)

- Gói audio filter tự mang thuật toán; hiệu ứng mới không cần sửa editor (user chốt 2026-12-11).
- Thuật toán là module WASM biên dịch sẵn, editor chạy bằng `wasmtime`. Không nhúng trình thông dịch Lua hay JS (user chốt 2026-12-11).
- Người viết gói dùng một trong vài ngôn ngữ phổ biến biên dịch ra WASM; repo Assets có mẫu cho từng ngôn ngữ (user chốt 2026-12-11): AssemblyScript (cú pháp TypeScript), Rust, C/C++ (clang), Zig, Go (TinyGo).
- ABI là ABI C thuần (chỉ số nguyên, số thực và vùng nhớ tuyến tính) nên mọi ngôn ngữ trên đều xuất được.
- Tham số plugin chỉnh được trong inspector như tham số effect khác (user chốt 2026-12-11): manifest khai báo từng tham số của khối wasm, `params` của preset là giá trị khởi đầu, giá trị đã chỉnh lưu trên clip trong project và đưa vào `gpufx_init`; đổi giá trị thì init lại nên preview = xuất. Khi nạp/cài, khai báo trong manifest phải khớp `gpufx_param_info` của module (id và khoảng), lệch là gói hỏng kèm lỗi rõ.
- Hiệu ứng "sốc tâm lý" (tiếng rít, chìm, chậm, hồi lại) là plugin đầu tiên, không thêm khối Rust riêng cho nó.

## Trong gói

- Khối mới trong `chain`: `{"kind": "wasm", "module": "shell-shock.wasm", "params": {"ring_hz": 4500, "recover_s": 6}}`. Khối wasm đứng chung chuỗi với các khối Rust sẵn có, vd `[wasm, reverb, gain]`.
- File `.wasm` nằm trong thư mục `wasm/` của gói. Nhiều item dùng chung một module được.
- Module tự khai báo tham số qua hàm `gpufx_param_*` (dưới); `params` trong preset ghi đè giá trị mặc định. Tham số lạ hoặc ngoài khoảng là lỗi gói.
- Khối wasm còn có `controls` (user chốt 2026-12-11): danh sách đúng các tham số module khai báo, mỗi mục `{"id", "label", "min", "max", "default", "step"?, "unit"?}`; `label` là khoá i18n trong `i18n/<code>.json` của gói. Bộ id, `min`, `max`, `default` (so ở `f32`) phải khớp `gpufx_param_info`, lệch là từ chối gói. Id của `controls` không trùng giữa các khối wasm của một item.
- Clip lưu giá trị đã chỉnh ở `audio_filter_params` (id → số, bỏ khỏi file khi rỗng); engine áp lên `params` của preset, kẹp vào khoảng của module, id không có trong item thì bỏ qua. Giá trị khác cho chuỗi khác nên cache/instance mới, `gpufx_init` lại.
- Cài gói: kiểm module (biên dịch thử, kiểm export, kiểm import), giới hạn kích thước file (đề xuất 8 MiB).

## ABI (phiên bản 1)

Mọi mẫu là `f32`, xen kẽ stereo (L, R, L, R…), sample rate và số kênh là của bộ trộn editor (`MIX_SAMPLE_RATE`, `MIX_CHANNELS`).

Module phải export:

| Export | Kiểu | Việc |
|---|---|---|
| `memory` | memory | Vùng nhớ tuyến tính |
| `gpufx_abi_version()` | `-> i32` | Trả `1` |
| `gpufx_param_count()` | `-> i32` | Số tham số |
| `gpufx_param_info(i, out_ptr)` | `(i32, i32) -> i32` | Ghi 44 byte mô tả tham số i tại `out_ptr`: byte 0–31 id ASCII `[a-z0-9_]` đệm byte 0, rồi `f32` little endian min (32), max (36), mặc định (40); trả 0 nếu ổn |
| `gpufx_alloc(bytes)` | `(i32) -> i32` | Cấp vùng nhớ cho editor ghi đệm vào |
| `gpufx_init(sample_rate, channels, max_frames, params_ptr)` | `(i32, i32, i32, i32) -> i32` | Khởi tạo với mảng `f32` tham số theo thứ tự `param_info`; trả 0 nếu ổn |
| `gpufx_reset()` | `()` | Xoá mọi trạng thái (bộ lọc, đệm vọng…) |
| `gpufx_process(in_ptr, out_ptr, frames, clip_frame)` | `(i32, i32, i32, i64) -> i32` | Xử lý `frames` khung (tối đa `max_frames`, hiện 4800); `clip_frame` là vị trí khung đầu tính từ đầu phần âm của clip (theo mẫu timeline), để plugin tính envelope theo thời gian; trả 0 nếu ổn |

Editor xin vùng nhớ qua `gpufx_alloc` (đệm vào, đệm ra, mảng tham số, chỗ ghi `param_info`) và kiểm biên mỗi lần đọc/ghi. Mã trả khác 0 của `gpufx_init` (vd 2 khi tham số ngoài khoảng) hay `gpufx_process` là lỗi plugin.

Tuỳ chọn: `gpufx_tail_seconds() -> f32` (độ dài "đuôi" để editor ước preroll; không có thì 3 giây).

Export khác (vd `_initialize`, `fminimum`, `fmaximum`, `fminimumf`, `fmaximumf` của TinyGo) được bỏ qua, editor KHÔNG gọi `_initialize`; chỉ import lạ mới bị từ chối.

Import: KHÔNG cho phép import nào, trừ `env.abort` (AssemblyScript) và các hàm toán `env.*` được liệt kê cứng nếu một ngôn ngữ cần; không có WASI. Module có import lạ thì từ chối khi cài.

## Chạy trong editor

- Tất định: bật chuẩn hoá NaN của wasmtime, tắt threads và relaxed SIMD; plugin không có đồng hồ, file, mạng hay số ngẫu nhiên ngoài seed của chính nó. Cùng input cho cùng output trên mọi máy.
- Khớp luật audio filter hiện có: chuỗi chia khối 1 giây theo lưới mẫu timeline, mỗi khối chạy từ preroll trước nó (`gpufx_reset` rồi chạy preroll), crossfade 10 ms với khối trước. Preview và xuất cho cùng mẫu dù tua từ đâu.
- An toàn: giới hạn bộ nhớ mỗi instance (đề xuất 64 MiB), giới hạn thời gian bằng fuel hoặc epoch; plugin trap, trả mã lỗi hay quá giờ thì khối đó thành im lặng (bypass) và editor báo lỗi một lần, không làm sập preview hay xuất.
- Biên dịch module một lần mỗi phiên (cache theo hash file); mỗi luồng audio có instance riêng.
- `wasmtime` lớn: đặt sao cho không làm `gpufx_shared.dll` vượt trần 65535 export (LNK1189).

## Mẫu cho người viết gói (repo Assets)

- `plugins/audio/templates/<ngôn ngữ>/`: mẫu tối thiểu (gain + tham số) kèm lệnh build ra `.wasm`, cho AssemblyScript, Rust (`wasm32-unknown-unknown`), C (clang `--target=wasm32`), Zig, TinyGo.
- `plugins/audio/shell-shock/`: plugin sốc tâm lý (tiếng rít sine 3–6 kHz có attack/hold/decay, low-pass và vang theo envelope hồi lại, pitch hạ nhẹ), viết bằng AssemblyScript; các preset `shell-shock`, `shell-shock-light`, `daze` dùng nó.
- Script build gom `.wasm` vào gói audio filter; file `.wasm` là sản phẩm build, cách commit theo lệ của repo.

## Thứ tự làm

1. Editor: khối `wasm`, nạp/kiểm module khi cài gói, chạy trong chuỗi, test tất định và an toàn (module test viết tay bằng WAT).
2. Assets: mẫu AssemblyScript và Rust (công cụ đã có trên máy), plugin shell-shock, preset.
3. Assets: mẫu C, Zig, TinyGo (cần cài clang, zig, tinygo).

## Đã làm

Bước 1 (2026-12-11, nhánh `feat/audio-wasm-plugins`):

- Khối `{"kind": "wasm", "module", "params"}` trong `FilterStage` ([audio_filter.rs](../../crates/engine/src/audio_filter.rs)); runtime, ABI và kiểm module ở [audio_wasm.rs](../../crates/engine/src/audio_wasm.rs). `module` là tên file trơn đuôi `.wasm` (không `/`), tối đa 64 tham số.
- wasmtime 51, chỉ bật `cranelift`, `runtime`, `std` (không WASI, component model, threads, async, cache); cấu hình: NaN canonicalization, relaxed SIMD tắt, threads tắt (feature không build). Không nhận WAT, chỉ nhận nhị phân.
- Giới hạn thời gian bằng **fuel** (tất định, không như epoch theo đồng hồ): `gpufx_init`/`gpufx_reset`/mô tả 200 triệu, mỗi lần `gpufx_process` 1 triệu + 20 000 mỗi khung. Bộ nhớ mỗi instance 64 MiB; module tối đa 8 MiB.
- Kiểm khi nạp: biên dịch, import chỉ `env.abort(i32,i32,i32,i32)`, đủ export đúng kiểu, `memory` 32-bit không shared, ABI 1, mô tả tham số hợp lệ (id không trùng, min ≤ mặc định ≤ max, hữu hạn), `gpufx_tail_seconds` hữu hạn ≥ 0, rồi chạy thử `gpufx_init` với giá trị mặc định. `params` của preset phải là tham số module khai báo và trong khoảng.
- Module biên dịch một lần mỗi tiến trình (cache theo hash + so bytes). Mỗi luồng giữ instance rảnh theo (module, giá trị tham số); mỗi lần chạy khối (chunk 1 giây + preroll) lấy một instance và gọi `gpufx_reset` trước. Preroll của khối wasm = `gpufx_tail_seconds` (mặc định 3 giây), cộng chung với các khối khác, tối đa 3 giây.
- Plugin trap, trả mã lỗi, gọi `abort` hay hết fuel: phần còn lại của lần chạy đó cho đầu vào đi qua nguyên (bypass), báo lỗi một lần mỗi module (`engine::take_audio_plugin_errors`, editor hiện trên thanh trạng thái, `Message::AudioPluginFailed`).
- `VoiceProcessor` chạy theo khối, từng khối DSP lần lượt (khối Rust vẫn cho đúng từng bit như chạy từng mẫu).
- Gói: file ở `wasm/<tên>.wasm`; bộ đọc gói ([audio_filter_pack.rs](../../crates/d3d12-backend/src/audio_filter_pack.rs)) nạp module khi đọc, module thiếu/hỏng thì từ chối cả gói; trình cài ([audio_filter_install.rs](../../crates/gpufx-editor/src/audio_filter_install.rs)) chỉ nhận `.wasm` trong `wasm/`, giới hạn file 8 MiB, tổng 32 MiB, và kiểm module trước khi đặt gói vào chỗ.
- LNK1189: wasmtime link thẳng vào engine (trong `gpufx_shared.dll`); các crate wasmtime/cranelift build opt-level 2 cả ở debug (ở opt-level 0 riêng wasmtime đã vượt 65535 export, opt 2 còn khoảng 14k), cùng cách của nhánh feat/templates cho crate font (đã cherry-pick commit 922b336). Dylib riêng cho wasmtime không được: rustc từ chối crate dùng chung (serde, hashbrown, sha2…) nằm trong hai dylib.
- Tham số chỉnh được (user chốt 2026-12-11): đã làm `controls` trong manifest + kiểm chéo với module, `Clip::audio_filter_params` + áp khi lấy chuỗi của clip. CHƯA làm: giao diện inspector (thanh trượt theo `controls`, nhãn theo i18n của gói), MCP đặt tham số.
- Test: [crates/engine/tests/audio_wasm.rs](../../crates/engine/tests/audio_wasm.rs) (module WAT viết tay: gain, envelope theo `clip_frame`, trạng thái + reset tất định khi tua, trap, vòng lặp vô hạn, mã lỗi, abort, import lạ, export thiếu/sai kiểu, quá bộ nhớ), test cài gói có wasm trong `audio_filter_install.rs`, test bộ đọc trong `audio_filter_pack.rs`.

## Câu hỏi còn mở

- Plugin lỗi: tạm cho đầu vào đi qua nguyên (bypass) thay vì tắt tiếng; chờ user chốt.
