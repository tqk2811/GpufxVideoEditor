# Plugin audio filter bằng WASM

Ghi thiết kế cho phép gói audio filter tự mang thuật toán xử lý âm thanh dưới dạng module WebAssembly, để thêm hiệu ứng mới mà không phải sửa editor. Người đọc: người phát triển editor, người viết gói, agent code. Liên quan: mục audio filter trong [plan-video-editor-vi.md](plan-video-editor-vi.md), [spec-package-manager-vi.md](spec-package-manager-vi.md). Code thắng tài liệu: thấy lệch thì sửa tài liệu theo code hoặc ghi backlog.

## Tóm tắt quyết định (đã chốt 2026-12-11)

- Gói audio filter tự mang thuật toán; hiệu ứng mới không cần sửa editor (user chốt 2026-12-11).
- Thuật toán là module WASM biên dịch sẵn, editor chạy bằng `wasmtime`. Không nhúng trình thông dịch Lua hay JS (user chốt 2026-12-11).
- Người viết gói dùng một trong vài ngôn ngữ phổ biến biên dịch ra WASM; repo Assets có mẫu cho từng ngôn ngữ (user chốt 2026-12-11): AssemblyScript (cú pháp TypeScript), Rust, C/C++ (clang), Zig, Go (TinyGo).
- ABI là ABI C thuần (chỉ số nguyên, số thực và vùng nhớ tuyến tính) nên mọi ngôn ngữ trên đều xuất được.
- Hiệu ứng "sốc tâm lý" (tiếng rít, chìm, chậm, hồi lại) là plugin đầu tiên, không thêm khối Rust riêng cho nó.

## Trong gói

- Khối mới trong `chain`: `{"kind": "wasm", "module": "shell-shock.wasm", "params": {"ring_hz": 4500, "recover_s": 6}}`. Khối wasm đứng chung chuỗi với các khối Rust sẵn có, vd `[wasm, reverb, gain]`.
- File `.wasm` nằm trong thư mục `wasm/` của gói. Nhiều item dùng chung một module được.
- Module tự khai báo tham số qua hàm `gpufx_param_*` (dưới); `params` trong preset ghi đè giá trị mặc định. Tham số lạ hoặc ngoài khoảng là lỗi gói.
- Cài gói: kiểm module (biên dịch thử, kiểm export, kiểm import), giới hạn kích thước file (đề xuất 8 MiB).

## ABI (phiên bản 1)

Mọi mẫu là `f32`, xen kẽ stereo (L, R, L, R…), sample rate và số kênh là của bộ trộn editor (`MIX_SAMPLE_RATE`, `MIX_CHANNELS`).

Module phải export:

| Export | Kiểu | Việc |
|---|---|---|
| `memory` | memory | Vùng nhớ tuyến tính |
| `gpufx_abi_version()` | `-> i32` | Trả `1` |
| `gpufx_param_count()` | `-> i32` | Số tham số |
| `gpufx_param_info(i, out_ptr)` | `(i32, i32) -> i32` | Ghi mô tả tham số i (id, min, max, mặc định) vào vùng nhớ theo cấu trúc cố định; trả 0 nếu ổn |
| `gpufx_alloc(bytes)` | `(i32) -> i32` | Cấp vùng nhớ cho editor ghi đệm vào |
| `gpufx_init(sample_rate, channels, max_frames, params_ptr)` | `(i32, i32, i32, i32) -> i32` | Khởi tạo với mảng `f32` tham số theo thứ tự `param_info`; trả 0 nếu ổn |
| `gpufx_reset()` | `()` | Xoá mọi trạng thái (bộ lọc, đệm vọng…) |
| `gpufx_process(in_ptr, out_ptr, frames, clip_frame)` | `(i32, i32, i32, i64) -> i32` | Xử lý `frames` khung; `clip_frame` là vị trí khung đầu tính từ đầu clip (theo mẫu timeline), để plugin tính envelope theo thời gian; trả 0 nếu ổn |

Tuỳ chọn: `gpufx_tail_seconds() -> f32` (độ dài "đuôi" để editor ước preroll; không có thì 3 giây).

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

## Câu hỏi còn mở

- Gói có cho người dùng chỉnh tham số plugin trong inspector không, hay chỉ preset cố định như các khối hiện có?
