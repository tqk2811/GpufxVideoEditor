# Backlog

### [Cao] Mô hình layer: việc còn lại sau giai đoạn 8

Giai đoạn 1-8 đã merge vào master (`3e3a12f`) và đã push. Luật ở `docs/designs/LayerRules-vi.md`, `TimelineRules-vi.md`, `McpRules-vi.md`, `TemplateRules-vi.md`; các lựa chọn tạm chờ user duyệt gom ở `docs/plans/spec-layer-model-vi.md` mục "Câu hỏi còn mở". Không còn test `#[ignore]` nào của mô hình layer. Còn treo:

1. Giai đoạn 9 (kế hoạch ở `docs/plans/spec-layer-model-vi.md`, nhánh `feat/layer-edit-direct`): editor còn sửa qua khung nhìn phẳng ghi ngược bằng `LayerProject::apply_flat` (`crates/engine/src/layer_view.rs`). Đã chuyển sang layer (editor và MCP, `layer_edit::change_clip_flat`, xem `LayerRules-vi.md` giai đoạn 9): lock, xếp theo nhịp, các trường clip giữ ở cả hai mô hình, kéo/trim/tách/đóng băng/xoá clip trên timeline (cả sang hàng khác và ra ngoài các hàng), `trim_source_in`, cắt theo cảnh, chữ/animation/kiểu phụ đề (`set_text`, `restyle_track` qua `set_track_subtitle`), placement, keyframe clip, censor, path, follow, bake lock, Ken Burns phẳng, auto reframe. Đợt 3 chuyển thêm: bake follow, thêm clip/chữ/censor/censor bám motion track/adjustment (thả media, nút thêm, MCP `clip_add`, `text_add`), thêm/xoá/ẩn hàng (MCP `track_add` không `parent`, `track_set_hidden`), cỡ khung xuất/fps. Đợt 4 (2026-12-19) chuyển thêm: thêm phụ đề (nhập SRT, MCP `subtitle_import_srt`, `subtitle_add_words`, chữ thêm vào hàng phụ đề), `face_censor` (nhóm {video, censor}), transition (thêm/đổi tham số/xoá), marker (cả kéo marker), nhịp theo nguồn, motion track và mẫu (`set_motion_track`, `set_track_sample` cả khi kéo, `apply_track_run`), dán thuộc tính, `DocHistory::rewrite_all` (dời đường dẫn), đổi nguồn tương đối/tuyệt đối và đặt ô chờ khi lưu template; bỏ `DocHistory::apply_then`. Đợt 5 (2026-12-19) chuyển thêm: `set_track_smooth` (cả kéo thanh trượt, MCP `track_smooth`) và xoá motion track (`layer_edit::set_track_smooth`/`remove_motion_track`, đổi link cả trong nhóm), xếp theo nhịp trên track âm thanh (`layer_edit::change_audio_clip_flat`: lệnh phẳng chỉ thấy các clip của track âm thanh đó, track âm thanh không có layer nên an toàn). Không còn lệnh nào của editor hay MCP ghi ngược qua khung nhìn phẳng. Đợt 6 (2026-12-19, nhánh `feat/layer-edit-final`, commit `83e51c7`): kéo giữ (`live_layers`) giữ `LayerProject` xem trước, nhả chuột ghi bằng `DocHistory::commit_layers`; đã bỏ `DocHistory::preview`/`commit_view`/`apply`, `EditorState::live_edit`/`run`/`apply_command`/`apply_agent_command`, `layers_fault` (khung nhìn xem trước không còn hỏng được); test của chúng chạy qua `run_clip`/`run_extras`/`run_layers`; project mới, nghe thử, proxy dựng thẳng `LayerProject` (`LayerProject::empty`, `of_clip`); autosave ghi `layers_shown()`. Còn: (a) bỏ `apply_flat` và nhánh `from_flat` của `Project::layer_project`: chương trình không còn gọi tới (chỉ test), nhưng thử bỏ (chuyển `from_flat` thành fixture test, `layer_project` báo lỗi khi khung nhìn bị sửa tay hoặc không có layer) làm đỏ 104 test: 31 test dựng project phẳng trong bộ nhớ rồi lưu/render/export/mở editor (`export::child`, `project_file`, `project_zip`, `template_save`, `project_bundle`, `tasks`, `face_censor`, `agent::run`, `gpufx-render/tests/export_ui.rs`, `gpufx-editor/tests/proxy_gpu.rs`, `engine/tests/layer_model.rs`), 24 test sửa tay khung nhìn rồi lưu/render (`render::tests` chữ, `gpufx-render/tests/motion.rs`, `template_apply`/`template_install` sửa `PROJECT_JSON`, `slot_overlay`, `editor::tests` ramp/freeze/split, `ui::tests`, `beats_file.rs`, MCP `mcp_http.rs`/`mcp_template_tools.rs` ghi file qua `from_flat_json(..).to_json()`), `track_edit::tests` (`rigged()` cố ý xoá `layer_origin`), so sánh round trip phẳng (`track_kind.rs`, `tracking.rs`). Các test đó cần dựng `LayerProject` (builder hoặc fixture `layers_of_flat` + `view()` ở chỗ dựng, và sửa trên layer thay vì sửa tay khung nhìn) trước khi bỏ; sau đó bỏ `template_save::slots_on_flat`, nhánh phẳng của `project_file::with_paths_mapped`/`project_bundle::relocate` và `relocate_flat`. (b) `ClipOrigin`/`TrackOrigin` còn cần chừng nào timeline/inspector còn đọc khung nhìn phẳng. (c) Gộp `ClipContent` vào `Clip` làm sau cùng (đổi định dạng file, tăng `SUPPORTED_VERSION`, sửa file mẫu ở submodule Assets).
2. Xếp theo nhịp trên track âm thanh vẫn chạy trên clip phẳng (track âm thanh không có layer); `count` của MCP giờ là số layer.
3. Timeline: vùng âm thanh chưa ghim khi cuộn dọc; track rỗng mở lại thành track video (`ViewHint` chỉ nhớ trong phiên).
5. Nhóm chưa bật được "Nội dung đẩy khung" (`auto_size`, validate từ chối; tạm, chờ user duyệt): khung nhóm theo hộp bao các layer con cần tính qua chuyển động/keyframe của con. Ghi ngày 2026-12-19.
6. MCP: các test MCP cũ (khoảng 320 lời gọi trong 7 file) còn gọi qua lớp đổi địa chỉ `call_flat` (`crates/gpufx-editor/tests/mcp_common/mod.rs`), nên viết lại theo địa chỉ layer; `track_add` còn giữ cho track hình rỗng (spec ghi bỏ).
7. Template: template mẫu version 2 (commit `d06c9ee` của submodule `external/GpufxVideoEditor-Assets`) đã push và con trỏ submodule đã dời (quyết định 17); còn build lại gói `.zip.gpufxpack` và phát hành. Ô hình chỉ cho layer một clip; hộp thoại "Lưu làm template" còn liệt kê theo khung nhìn phẳng.
8. Sau review nhánh `feat/layer-model-fix` (2026-12-13), còn hoãn ((a) cỡ canvas theo khung trên khung xuất và (c) tay xoay đo theo trục cha đã làm trên nhánh `feat/layer-canvas-res`): (a') cỡ canvas chưa tính skew và scale pose của follow/lock (của layer và nhóm), canvas không bao giờ nhỏ hơn khung xuất (layer nhỏ vẫn tốn ảnh cỡ khung xuất); tham số effect đo bằng pixel đang nhận dạng qua chữ "pixels" trong mô tả manifest (nên thêm khai báo đơn vị `"unit": "px"` vào manifest gpufx-core); chưa có trần tổng số byte của pool khi nhiều cỡ canvas cùng sống trong 120 khung; reviewer đề xuất (chưa làm, cần user chọn): đo cỡ canvas theo 4 góc khung ở khung hiện tại (thay vì scale lớn nhất cả đời layer) có bước làm tròn và độ trễ (hysteresis), bỏ sàn cỡ khung xuất, để layer nhỏ tốn ít ảnh và keyframe xa không đổi cỡ canvas; (d) các mục reviewer để lại: đo chữ ở chiều cao cố định (hinting), `TEXT_MEASURE` đặt trước compositor, `scene_of` so sánh cả project mỗi khung, scale pose của follow nhóm cho độ sắc chữ, thông báo `arrange_on_beats`, `view_hint` trên track nhóm; (e) chưa có test tích hợp MCP trên phiên có layer cho `track` trong kết quả `subtitle_*` (phiên file của test là khung nhìn phẳng) và cho chọn clip sau khi kéo clip ra khỏi layer nhiều clip.
9. Điểm neo và nội dung đẩy khung (sau review nhánh `feat/layer-anchor`, 2026-12-19): (a) đổi neo với keyframe xoay/scale/skew chỉ đúng tại các keyframe, giữa hai keyframe khung lệch chút (xoay không tuyến tính); muốn đúng hẳn thì cần bake dày hoặc đổi cách nội suy; (b) Ken Burns và auto reframe trên layer video/sticker bật `auto_size`: khung nở theo zoom lớn nhất nên hình không còn bị khung cắt, hiệu ứng thành ảnh co giãn trong khung lớn; cần chốt từ chối hay tự tắt `auto_size` (hỏi user); (c) editor đo tỉ lệ nguồn đồng bộ mỗi lần vẽ overlay (một `stat` mỗi nguồn, header chỉ đọc lần đầu); project nhiều nguồn `auto_size` có thể cần nhớ theo revision; (d) hàm đo chữ `TEXT_MEASURE` vẫn là `OnceLock` toàn cục (chỉ phụ thuộc font, không phụ thuộc đường dẫn project), font của gói/tệp tương đối vẫn đo bằng font mặc định.

Ghi ngày 2026-12-13.

### [Vừa] Bộ lọc âm thanh có trạng thái: xử lý theo khối 1 giây + preroll tới 3 giây tốn CPU

`crates/engine/src/audio_filter.rs` (`FilterCache`) chạy chuỗi có trạng thái (reverb, echo, chorus, whisper, lọc) theo khối 1 giây, mỗi khối chạy lại từ preroll tối đa 3 giây trước nó, nên mỗi giây âm thanh tốn tới 4 giây xử lý. Cần đo với project có 8 clip dùng "giọng trong đầu" cùng lúc. Hướng xử lý: giữ processor chạy liên tục khi đọc tuần tự (chỉ dựng lại preroll khi seek); `read_clip_audio` trong `crates/engine/src/audio_mix.rs` lập lịch cả project cho mỗi lần đọc, nên lọc segment theo clip thay vì cả project; `audio_identity` cùng file clone cả `Clip` mỗi khối để so khớp, nên đổi sang so khoá nhẹ (hash hoặc revision) thay vì clone. Ghi ngày 2026-12-11.

### [Thấp] Plugin audio filter: biên dịch JS/TS sang WASM ngay trong editor

User hoãn (2026-12-11): hiện plugin phải biên dịch sẵn ra `.wasm` bên ngoài (mẫu trong repo Assets, `plugins/audio/templates/`), editor chỉ nạp module nhị phân ([spec-audio-wasm-plugin-vi.md](plans/spec-audio-wasm-plugin-vi.md)). Muốn người dùng viết plugin bằng AssemblyScript/TypeScript rồi chạy luôn thì có hai hướng: (1) chế độ nhà phát triển gọi `asc` của Node đã cài trên máy (nhẹ, nhưng phụ thuộc Node và npm); (2) nhúng một engine JS kèm trình biên dịch `asc` vào editor (không cần cài gì, nhưng nặng và phải giữ phiên bản `asc`). Ghi ngày 2026-12-12.

### [Thấp] Speed ramp: clip có ramp phát không tiếng, chưa tách được

Clip có `ramp` (`crates/engine/src/speed_ramp.rs`) bị bỏ khỏi bộ trộn tiếng (`audio_schedule.rs`), vì bộ kéo giãn WSOLA (`stretch.rs`) chỉ nhận một tốc độ cố định mỗi clip. Muốn có tiếng cần kéo giãn tốc độ thay đổi theo từng khối. Tách (`split_clip`) và đóng băng (`freeze_frame`) clip có ramp đang bị từ chối (`RampedClip`); cần cắt đường cong thành hai phần (ease bị cắt giữa chừng không biểu diễn đúng bằng ease cùng loại). Ghi ngày 2026-12-09.

### [Thấp] Lưu kèm gói: tệp đóng gói vẫn ghi trên luồng UI, tiến độ chỉ theo số tệp

Chép media và gói của "Lưu kèm gói" đã chạy nền (`BundleJob` trong `crates/gpufx-editor/src/project_bundle.rs`), huỷ được giữa hai khối 4 MiB. Còn lại: `project_zip::write_packed` (tuỳ chọn tệp `.zip.gpufxproj`) vẫn chạy đồng bộ trên luồng UI sau khi ghi JSON; thanh tiến độ chỉ tính theo số tệp nên đứng yên khi chép một tệp lớn sang ổ khác. Ghi ngày 2026-11-20, cập nhật 2026-11-30.

### [Thấp] Xoá nền: matte chạy trên ảnh đã kéo giãn theo khung project

`crates/d3d12-backend/src/compositor.rs` (`matted_picture`) đưa model ảnh nguồn đã scale méo về kích thước project rồi mới đặt đúng tỉ lệ, nên MODNet (giữ tỉ lệ) thấy ảnh méo; nên chạy ở kích thước theo tỉ lệ nguồn. Mỗi clip có temporal mở thêm một decoder thứ hai; cửa sổ temporal bắt đầu `temporal` bước khung (theo fps của stream) trước khung hiện tại, nên nguồn VFR có khoảng trống lớn có thể lấy ít khung hơn. Ghi ngày 2026-11-17.

### [Thấp] Xoá nền: tạo tài nguyên GPU mới mỗi khung

`MatteShaper::encode` (`crates/d3d12-backend/src/matte.rs`) tạo buffer uniform và bind group cho mỗi pass, `run_matte` tạo một texture matte mới cho mỗi khung chưa có trong cache, và `shape_into` import lại texture storage của ảnh đích mỗi lần. Chạy được nhưng tốn cấp phát; nên giữ pool texture theo cỡ model, buffer uniform dùng lại và cache view storage theo ảnh. Ghi ngày 2026-11-17.

### [Thấp] Xoá nền: preview lệch export khi xem bằng proxy

Preview dùng file proxy (độ phân giải thấp) thì model chạy trên ảnh proxy, nên mặt nạ khác bản export (luôn đọc file gốc); khoá cache theo file giải mã nên hai bên không trộn lẫn. Preview khớp từng pixel với export chỉ khi không dùng proxy và cùng kích thước output. Nên cân nhắc cho clip có xoá nền đọc file gốc, hoặc ghi chú trong giao diện. Ghi ngày 2026-11-17.

### [Vừa] Project không biết phiên bản gói nó dùng

`crates/gpufx-editor/src/package_import.rs` (`install_zip`) trả về `packages/gpufx/user/<id>.zip`, và project lưu đúng chuỗi đó, không kèm phiên bản. Việc lấy lại gói khi đổi máy đã có tuỳ chọn "Lưu kèm bản sao các gói project dùng" (`crates/gpufx-editor/src/package_manager.rs`, xem `docs/plans/spec-package-manager-vi.md`), nhưng khi hai máy cài hai bản khác nhau của cùng một gói thì vẫn không phân biệt được bản cũ với bản mới. Nên cân nhắc lưu phiên bản trong project và cảnh báo khi lệch. Ghi ngày 2026-11-10, cập nhật 2026-11-17.

### [Thấp] Quản lý gói: phụ thuộc gián tiếp và tên gói trần không được tính

`pack_uses` (`crates/gpufx-editor/src/package_manager.rs`) chỉ thấy gói mà project nêu trực tiếp. Gói hiệu ứng mà một item animation clip gọi theo id manifest (vd `io.github.tqk2811.circle-grow`) không được liệt kê khi gỡ, không được chép kèm project và không được đề nghị cài lại. Tên gói trần (`mix`, không có `packages/gpufx/<nhóm>/`) cũng không khôi phục được từ bản sao vì không biết nhóm. Việc chép bản sao chạy đồng bộ trên luồng UI khi lưu, gói lớn (font) làm cửa sổ khựng. Ghi ngày 2026-11-17.

### [Thấp] Tua clip GOP dài vẫn chậm khi tắt proxy

Clip H.264 GOP 250 có B-frame tua p95 502 ms so với ngưỡng đề xuất 200 ms (kết quả POC giai đoạn 0, `docs/plans/result-poc-phase0-vi.md` ở commit 627f867, đã xoá). Chế độ proxy Tự động nay tạo proxy cho cả video có keyframe cách nhau quá `AUTO_LONG_GOP` (2 giây, lựa chọn tạm; `crates/gpufx-editor/src/proxy.rs`, đọc bằng `probe_keyframe_gap`), nhưng khi tắt proxy, hoặc trong lúc proxy chưa làm xong, clip GOP dài vẫn tua chậm. Nên cân nhắc cache hoặc giải mã trước quanh playhead. Ghi ngày 2026-11-09, cập nhật 2026-11-30.

### [Thấp] PoC vẫn chờ decoder rảnh trên CPU trước mỗi lần mix

`D3d12Decoder::wait_until_idle` ở `crates/poc/src/decoder.rs` (dùng trong `player.rs`, `mix_bench.rs`) vẫn chặn CPU tới khi decode xong trước mỗi `mix`. Editor đã chuyển sang chờ trên GPU: `SequentialDecoder::set_wait_queue` cho `wait_idle` xếp `ID3D12CommandQueue::Wait` lên queue của compositor (2026-12-09, test `times_a_multi_clip_decode_and_mix` của `gpufx-render`: p50 7,5 → 5,6 ms/khung). PoC chỉ là bản thử, sửa khi còn dùng nó để đo. Ghi ngày 2026-11-09.

### [Thấp] Proxy của clip đã xoá vẫn được giữ mở

`ProxyManager` (`crates/gpufx-editor/src/proxy.rs`) không quên nguồn đã có proxy khi clip của nó bị xoá khỏi project, nên `sync_held` vẫn giữ handle file proxy đó (chặn editor khác dọn nó) tới khi đổi chế độ sang Tắt hoặc đóng app. Nên chỉ giữ proxy của các nguồn trong lần `request` gần nhất. Ghi ngày 2026-11-30.

### [Thấp] Một file qua nhiều chuỗi đường dẫn thành nhiều mục proxy

`ProxyManager` (`crates/gpufx-editor/src/proxy.rs`) và `ProjectPaths::video_decode_source` lấy khoá map là `std::path::absolute` của đường dẫn, không chuẩn hoá hoa/thường, symlink/junction hay UNC so với ổ đã map; cùng một file qua hai chuỗi khác nhau thành hai mục và (vì `path_key` `proxy.rs:105` chỉ hạ chữ thường) có thể tạo hai proxy. Nên chuẩn hoá bằng `canonicalize`/file ID trước khi làm khoá. Ghi ngày 2026-11-17.

### [Thấp] Hàng đợi proxy một luồng FIFO, không ưu tiên clip gần playhead

`work` (`crates/gpufx-editor/src/proxy.rs:643`) làm từng proxy theo thứ tự yêu cầu; project nhiều video 4K thì clip đang xem có thể phải chờ cả hàng. Nên ưu tiên nguồn gần playhead/đang chọn, và cân nhắc chạy song song khi GPU còn rảnh. Recheck dấu file cũng đợi proxy đang chạy xong mới tạo lại. Ghi ngày 2026-11-17.

### [Thấp] Capture của agent xen preview làm dựng lại compositor khi có proxy

Khi có proxy, preview dùng `ProjectPaths` riêng còn capture của agent dùng bản gốc; `D3d12Producer::use_paths` (`crates/gpufx-editor/src/preview/backend.rs:64`) bỏ compositor mỗi khi paths đổi, nên capture xen với preview dựng lại graph mỗi lần đổi. Nên giữ compositor riêng cho capture. Ghi ngày 2026-11-17.

### [Thấp] Proxy dùng nhịp khung tròn tick thay vì phân số chính xác của nguồn

`crates/gpufx-editor/src/proxy.rs` (`proxy_project`) đặt nhịp của project proxy là `FrameRate::from_frame_duration` của khung tròn tick (`proxy_frame_duration`), nên nguồn 23,976 fps cho proxy 90000/3753 = 30000/1251, hiện là "23.981 fps", thay vì 24000/1001. Giữ vậy để khung proxy khớp `ProxyTiming::proxy_time` (bước đều theo tick, `crates/d3d12-backend/src/paths.rs`). Muốn proxy đúng nhịp nguồn thì phải dùng `FrameRate` của nguồn và viết lại `proxy_time` theo mốc khung phân số. Ghi ngày 2026-11-17.

### [Thấp] Proxy chế độ Tự động chỉ xét chiều cao, proxy tối đa 60 fps

`ProxyMode::wants_shape` (`crates/gpufx-editor/src/proxy.rs`) chỉ xét cao hơn 1080 hoặc GOP dài; chưa xét fps cao hay codec nặng (HEVC 10-bit, AV1). `proxy_frame_duration` (`proxy.rs`) kẹp tốc độ khung về 60 fps vì project không cho nhanh hơn, nên nguồn 120 fps có proxy 60 fps và preview đọc proxy theo thời gian của gốc (`preview_file` bỏ `ProxyTiming`), lệch dưới một khung proxy. Nguồn VFR (avg khác `r_frame_rate`) cũng không giữ PTS gốc: proxy lấy mẫu theo `r_frame_rate` làm tròn xuống và đọc theo thời gian của gốc, nên khung hiện ra có thể là khung gốc trước đó tối đa một bước proxy; muốn khớp tuyệt đối phải mã proxy giữ PTS gốc. Ghi ngày 2026-11-17.

### [Thấp] Agent không xem được trạng thái proxy

Chưa có tool MCP `proxy_status`/`proxy_create` (`crates/gpufx-editor/src/window.rs`, `impl AgentHost for Session`). Capture của agent luôn đọc file gốc; nên thêm tool nếu agent cần biết hoặc yêu cầu tạo proxy. Ghi ngày 2026-11-17.

### [Thấp] Âm thanh clip phát ngược seek một lần mỗi chunk

`crates/engine/src/stretch.rs` (`ReverseReader`, `REVERSE_CHUNK` 16384 khung) đọc file theo chiều lùi, và mỗi chunk đọc bằng `AudioSource::read_fresh` (seek mới, preroll 200 ms ở `crates/d3d12-backend/src/audio.rs`) để mẫu chỉ phụ thuộc vị trí, preview trùng bit với export. Giá phải trả: mỗi chunk khoảng 1/3 giây lại giải mã thêm 200 ms preroll, và chi phí seek tăng theo độ dài clip. Nên cân nhắc chunk lớn hơn, hoặc giải mã cả đoạn nguồn của clip ngược một lần vào bộ nhớ khi nó ngắn. Ghi ngày 2026-11-17.

### [Thấp] Decoder phát ngược: báo GOP dài lên giao diện, trần bộ nhớ chung, biên khung khi pts làm tròn lên

`crates/d3d12-backend/src/decoder/reverse.rs`:

- `ReverseDecoder::slow_gop` báo khi GOP dài hơn nhiều lần ring + cache (lúc đó mỗi khung bị giải mã lại nhiều lần), nhưng chưa có đường đưa lên thanh trạng thái: decoder nằm trong `FrameRenderer` của engine, compositor và editor chưa đọc được. Nên nối lên và gợi ý bật proxy (tính năng proxy ở nhánh `feat/proxy`).
- Trần VRAM của ring (`RING_BUDGET` 256 MB) và RAM của cache (`CACHE_BUDGET` 768 MB) tính riêng từng clip phát ngược, chưa có trần chung khi nhiều clip ngược cùng mở.
- `floor_pts` lấy pts sàn để khung "1 tick trước biên" không bị làm tròn sang khung sau; với stream ghi pts trễ lên một đơn vị, khung cuối/đoạn giữ cuối của clip ngược có thể rơi xuống khung ngay dưới `source_in`.
- Chưa có test với nguồn HDR/P010 phát ngược (đường tải khung từ cache RAM lên pool) và chưa đo tua clip ngược trong editor.

Ghi ngày 2026-11-17.

### [Thấp] Clip phát ngược đọc quá cuối nguồn khi kéo đầu hoặc có transition vào

`crates/gpufx-editor/src/timeline/drag.rs:88` (`clamp_trim`, nhánh `TrimStart`) và `crates/engine/src/edit.rs` (`trim_start`): clip phát ngược kéo đầu ra trước là đọc lên phía cuối nguồn, nhưng project không biết độ dài nguồn nên không chặn (giống `trim_end` của clip xuôi). Transition vào clip phát ngược cũng đọc phía trên `source_end`, có thể vượt cuối file. Cần độ dài nguồn đã probe; có thể dùng `EditorState::source_remaining` để chặn như ô thời lượng. Ghi ngày 2026-11-17.

### [Thấp] Ý tưởng: clip phát ngược ưu tiên proxy toàn khung I

Khi tính năng proxy (nhánh `feat/proxy`) bật, clip phát ngược nên đọc từ proxy toàn khung I (hoặc GOP rất ngắn): mỗi khung giải mã đúng một lần, không cần ring lớn hay cache RAM của `crates/d3d12-backend/src/decoder/reverse.rs`. Ghi ngày 2026-11-17.

### [Thấp] Ảnh hỏng chỉ lộ khi render

`crates/d3d12-backend/src/paths.rs:277` chỉ kiểm được đường dẫn và phần mở rộng của ảnh, không kiểm nội dung; ảnh hỏng qua được validate và chỉ báo lỗi lúc tới khung có clip đó. Nên kiểm header lúc thêm clip hoặc lúc validate. Ghi ngày 2026-11-10.

### [Thấp] Khung mực glyph vẫn đo lại ở mỗi vòng co chữ

`TextRasterizer` (`crates/gpufx-text/src/lib.rs`) đã nhớ khung mực theo `CacheKey` (commit 46d1dfb), nên glyph lặp lại và các lần vẽ/đo lại cùng chữ không đo lại. Nhưng mỗi vòng co chữ (tới 8 vòng) đổi cỡ font nên `CacheKey` đổi, vẫn đo lại toàn bộ glyph ở mỗi vòng. Hướng: đo khung ở một cỡ rồi co theo tỉ lệ, hoặc khoá cache theo glyph + font không kèm cỡ. Trần 8192 khung của cache là số tạm, chờ user duyệt. Ghi ngày 2026-11-25.

### [Thấp] Trần cache ảnh 1 GiB tính riêng từng compositor

`crates/d3d12-backend/src/compositor.rs` `STILL_CACHE_BYTES` áp cho từng `D3d12Compositor`, nên preview và export chạy cùng lúc có thể giữ gấp đôi. Nên dùng chung bộ đếm theo `Gpu` nếu số lượng compositor tăng. Ghi ngày 2026-11-10.

### [Thấp] Ảnh có tỉ lệ cực đoan bị overlay kẹp scale

`crates/d3d12-backend/src/compositor.rs` `place` truyền `height` theo `PlacedRect`, mà package overlay giới hạn `scale`/`height`; ảnh rất dài hoặc rất cao với placement lớn có thể bị kẹp nên méo so với khung đã chọn. Nên kiểm và báo hoặc tách nhiều bước. Ghi ngày 2026-11-10.

### [Thấp] Transition nhận màu premultiplied như straight

`crates/d3d12-backend/src/compositor.rs` `transition` (dòng gán `premultiplied = see_through`) đưa ảnh đã `place` vào gpufx với cờ `premultiplied` tắt, nên shader transition tính trên màu premultiplied (xem `external/FFmpegGpuFilter/crates/gpufx-core/src/frame.rs:258` nói effect phải thấy straight). Mix tuyến tính vẫn đúng, nhưng effect đổi màu làm sai vùng bán trong suốt. Nên báo `premultiplied` ở input transition. Ghi ngày 2026-11-10.

### [Thấp] Ảnh đổi trên đĩa vẫn dùng bản cũ cho tới khi rời clip

`crates/d3d12-backend/src/compositor.rs` `load_still` kiểm dấu file khi mở decoder, nên đang ở trong clip ảnh thì đổi file không được cập nhật tới khi clip được mở lại. Chấp nhận được vì rẻ; nên có tín hiệu làm mới nếu cần. Ghi ngày 2026-11-10.

### [Thấp] Fence theo khung đã cấp phát, chưa theo khung đã submit

`crates/poc/src/decoder.rs:52-58` và `crates/d3d12-backend/src/decoder.rs:36-44` theo dõi khung qua `get_buffer2`. Nếu cấp phát xong mà không submit (slice hỏng), fence mới nhất có thể không phủ các decode trước đó. Chưa gặp với clip H.264 đã thử; điều này suy từ cách FFmpeg hoạt động, chưa kiểm chứng. Ghi ngày 2026-11-09.

### [Thấp] Chưa cô lập nguồn lỗi validation #1334

Debug layer báo #1334 (CopyTextureRegion trên COPY list) 24 lần. Số lần khớp bước đọc ngược pixel `av_hwframe_transfer_data` trong kiểm tra, nhưng chưa cô lập (`POC_D3D12_DEBUG=1`). Ghi ngày 2026-11-09.

### [Thấp] Benchmark POC chưa kiểm hết tính đúng của ảnh

Blend của `crates/poc/src/mix_bench.rs` chỉ kiểm ở 3 vị trí tua, ma trận màu lấy cùng nguồn với gpufx, khung lúc phát chưa kiểm, player chưa thao tác bằng tay. Bộ test tự động của engine đã có (`crates/gpufx-render/tests/`), nhưng không có test nào chứng minh được việc chờ decoder (`wait_idle`) thật sự chặn đúng lỗi tham chiếu đồng thời: bỏ nó đi thì test có thể vẫn xanh, vì lỗi loại này không lộ thành sai ảnh ổn định. Ghi ngày 2026-11-09.

### [Vừa] Encoder d3d12va (zero-copy) chưa dùng được

`crates/d3d12-backend/src/encoder.rs` đã dùng các encoder phần cứng nhận khung NV12 từ CPU (`*_nvenc`, `*_qsv`, `*_amf`, `*_mf`) cho cả H.264 và HEVC, nhưng `h264_d3d12va`/`hevc_d3d12va` vẫn chưa dùng được: chúng đòi `AV_PIX_FMT_D3D12` (hw frames context). Muốn dùng cần đưa khung đã ghép trên GPU thẳng vào hw frames context của FFmpeg (zero-copy), bỏ bước đọc RGBA về CPU và đổi sang NV12 trên CPU. Ghi ngày 2026-11-09, thu hẹp ngày 2026-11-16.

### [Thấp] Đường giải mã phần mềm hạ chroma 4:2:2 / 4:4:4 xuống 4:2:0

`crates/d3d12-backend/src/decoder/software.rs` đổi mọi khung D3D12VA không nhận (H.264 4:2:2, ProRes, FFV1, HEVC 4:4:4...) sang NV12/P010 bằng libswscale vì đầu vào D3D12 của gpufx-core chỉ đọc NV12/P010/RGBA. Màu đúng (test `crates/gpufx-render/tests/source_formats.rs` so với ffmpeg), nhưng mất nửa độ phân giải chroma, lộ ở viền chữ màu hoặc khi keying. Giữ đủ chroma cần đường planar (hoặc RGBA64) cho đầu vào D3D12 trong gpufx-core. Ghi ngày 2026-11-17 (tạm chọn khi làm đường dự phòng phần mềm).

### [Thấp] Đường giải mã phần mềm upload đồng bộ từng khung

Mỗi khung của `FrameConverter::convert` chờ `av_hwframe_transfer_data` upload xong (FFmpeg chờ queue rỗng) và chuyển đổi trên CPU, nên nguồn 4K 4:2:2 phát chậm. Nên upload bất đồng bộ hoặc chuyển màu bằng shader; tạm thời proxy là cách xem mượt. Ghi ngày 2026-11-17.

### [Thấp] Giải mã phần mềm H.264/HEVC 4:2:2 / 4:4:4 gần như chạy một luồng

`SequentialDecoder` dùng slice threads cho nguồn dự đoán là phần mềm (frame threads sẽ gọi `track_started_frame` từ nhiều luồng), mà x264/x265 mặc định mã hoá một slice mỗi khung nên thực tế chỉ một luồng giải mã. Cân nhắc `FF_THREAD_FRAME` cho stream chắc chắn đi phần mềm (khi không có D3D12 thì không cần theo dõi fence), kèm kiểm an toàn luồng của callback. Ghi ngày 2026-11-17.

### [Thấp] Clip đảo ngược lệch một khung với time base 1/1000 (MKV)

`ReverseDecoder` làm tròn xuống (`floor_pts`) còn khung MKV lưu timestamp đã làm tròn lên (khung 61 ở 2033 ms thay vì 2033,33), nên tại ranh giới khung clip đảo ngược hiện khung sau đó một khung. Thấy khi viết `source_formats.rs` với clip MKV (đã đổi sang MP4 để tránh); chưa sửa. Ghi ngày 2026-11-17.

### [Thấp] Seek đầu tiên trong MPEG-TS ghép có thể rơi vào GOP sau

Clip `.ts` ghép bằng concat demuxer (start_time 1,47 s) cho khung đầu tiên là khung 30 thay vì 0: seek ban đầu của `SequentialDecoder` không thử lùi lại như `skip_ahead`. Chưa kiểm với file TS thường. Ghi ngày 2026-11-17.

### [Thấp] Proxy của nguồn đổi kích thước giữa chừng giữ khung hình phần đầu

Proxy dựng theo kích thước và tỉ lệ đầu file (`ProxyFile::display_aspect`), nên phần sau có tỉ lệ khác bị letterbox bên trong khung đó rồi mới đặt vào project; export từ bản gốc đặt trực tiếp. Kết quả gần giống nhưng có thể chênh viền. Ghi ngày 2026-11-17.

### [Thấp] Đưa clip về kích thước project đang kéo giãn, downscale chỉ bilinear

Package `scale` của `crates/d3d12-backend/src/compositor.rs` kéo giãn thẳng theo kích thước project, không giữ tỉ lệ và không có bộ lọc chất lượng cao hơn bilinear khi thu nhỏ mạnh (4K về 1080p). Cần chốt cách fit/fill ở giai đoạn sau và xem xét mipmap hoặc bicubic. Ghi ngày 2026-11-09.

### [Thấp] Layer dưới cùng chưa ghép lên nền đen

`crates/engine/src/render.rs` dùng thẳng ảnh của layer dưới cùng làm canvas. Nếu effect của layer đó tạo alpha nhỏ hơn 1 thì kết quả giữ alpha đó (encoder bỏ alpha). Hiện mọi nguồn là opaque nên chưa lộ. Ghi ngày 2026-11-09.

### [Thấp] Hiệu năng render còn chờ CPU theo từng khung

`D3d12Compositor::read` đọc ngược mỗi khung và chờ CPU, hash SHA-256 và NV12 chạy trên CPU; 1080p bản debug khoảng 6 khung/giây. Chưa đo bản release, chưa dùng đồng bộ GPU cho đường encode. Ghi ngày 2026-11-09.

### [Vừa] Demuxer open-GOP hoặc seek theo DTS có thể trả khung đầu sau seek muộn hơn đích

`crates/d3d12-backend/src/decoder.rs:348-352` và `:365` nhận khung đầu tiên sau seek dù pts của nó lớn hơn đích, coi như nguồn bắt đầu ở đó. Với demuxer seek theo DTS hoặc luồng open-GOP, khung đầu sau seek có thể muộn hơn đích trong khi khung đúng nằm trước nó, và lỗi này bị bỏ qua âm thầm. Chưa kiểm chứng; các test hiện chỉ dùng MP4 closed-GOP. Ghi ngày 2026-11-09.

### [Vừa] Hai đường màu độc lập: shader gpufx và hàm rgba_to_nv12 viết tay

Giải mã và ghép dùng shader gpufx, còn xuất dùng `rgba_to_nv12` ở `crates/d3d12-backend/src/encoder.rs:185-207` với hệ số nguyên tự viết, nên sai lệch giữa hai đường không có gì kiểm (lỗi hệ số Cb từng nằm ở đây). Nên cân nhắc swscale hoặc cho gpufx xuất thẳng NV12. Kèm vấn đề vị trí mẫu chroma: trung bình 2x2 là đặt chroma ở tâm khối, trong khi H.264 thường là left-sited, và encoder không đặt `chroma_sample_location`. Ghi ngày 2026-11-09.

### [Thấp] Khoảng trống của bộ test render

`the_decoder_seeks_only_to_go_backward` không đếm số lần seek (`crates/gpufx-render/tests/pipeline.rs:226-241`). Ngưỡng 16 của test chuyển cảnh (`crates/gpufx-render/tests/pipeline.rs:161`) che việc lấy nhầm clip `to` ở tiến độ thấp. Chưa có test cho: giữ khung đầu, màu, `start_time` khác 0, đường dẫn tương đối ở CLI, mẫu giữa GOP. Ghi ngày 2026-11-09.

### [Thấp] Dọn dẹp rải rác ở engine và backend

`canvas` không được giải phóng trên đường lỗi (`crates/engine/src/render.rs:264-282`). Thư mục package mặc định là đường dẫn lúc build (`crates/gpufx-render/src/main.rs:68`), không chạy được khi file thực thi được chép đi. `Decoder::wait_idle` trong trait trung lập là khái niệm riêng của D3D12VA. Ghi ngày 2026-11-09.

### [Thấp] Crossfade tiếng dựa vào độ dài file lấy từ duration của container

Crossfade tiếng chỉ chạy trên phần cửa sổ mà cả hai clip đều có tiếng (`fitted` trong `crates/engine/src/audio_schedule.rs`). Độ dài file lấy từ duration của container (`AudioFileDecoder::length`, cache theo đường dẫn trong `AudioFiles`), nên có thể sai: AAC lệch vài chục ms, MP3 VBR không có header Xing/VBRI có thể sai nhiều. Độ dài sai chỉ làm crossfade dài hoặc ngắn hơn, hoặc rơi vào chỗ im lặng, không làm lệch sync, và preview vẫn khớp export. Hai file nguyên nối nhau thành cắt có dốc chống tách 128 mẫu ở mỗi phía (lựa chọn tạm, chưa được user chốt). Cache độ dài không biết file đổi trên đĩa trong lúc luồng phát còn sống. Nên làm nếu gặp nguồn có duration sai: đo độ dài thật bằng cách decode tới cuối, một lần cho mỗi file. Ghi ngày 2026-11-17.

### [Thấp] Hai ghi chú về chất lượng tiếng

Clip liên tục bị cắt tại tick không chia hết cho 15 thì lặp hoặc rớt tối đa 1 mẫu ở chỗ nối, có thể gây tiếng tách. Crossfade công suất đều của tiếng tương quan (hai nửa của một clip bị cắt) đạt đỉnh khoảng +3 dB và có thể bị chặn ở mức tối đa. Ghi ngày 2026-11-09.

### [Thấp] Downmix 5.1 không chuẩn hoá, và hai nhánh decoder chưa có test

Resampler ở `crates/d3d12-backend/src/audio.rs:430` xuất float và không chuẩn hoá, nên downmix 5.1 có thể vượt 1.0 và bị tính là clamp khi mix. Chưa đo trên nguồn 5.1 thật. Nhánh lấp khoảng trống timestamp (`crates/d3d12-backend/src/audio.rs:406`, mới có unit test cho giới hạn) và nhánh đổi định dạng giữa dòng (`crates/d3d12-backend/src/audio.rs:393-397`) chưa có test trên file thật. Nên làm vì âm có thể méo mà không có gì báo, và hai nhánh này khó tái hiện khi có lỗi. Ghi ngày 2026-11-09.

### [Thấp] AAC trong Matroska vẫn mất priming khi seek về đầu

Seek về đầu của AAC trong MKV vẫn sai khoảng 1024 mẫu đầu (đo được sai 0,23 so với `ffmpeg` giải mã không seek), dù AAC trong MP4 đã đúng sau bản sửa `seek_demuxer` ở `crates/d3d12-backend/src/audio.rs`. Gói priming có timestamp -21 ms; nhiều khả năng demuxer Matroska kẹp timestamp seek về mục cue đầu rồi bỏ qua gói trước đó, chưa kiểm chứng bằng log. Nên làm nếu nguồn MKV là chuyện thường gặp, vì đầu clip nghe bị rè. Ghi ngày 2026-11-09.

### [Thấp] Hút mép khi kéo sang track mới hoặc thả từ thư viện không có đường báo hiệu

Kéo clip ra ngoài các hàng và kéo file từ thư viện vẫn hút mép lúc thả, nhưng không vẽ đường dọc nên clip có thể lệch tới 8 điểm so với con trỏ mà không thấy trước (`crates/gpufx-editor/src/ui/timeline_panel.rs`, `draw_drag_preview`, `handle_media_drop`). Nên làm để hành vi nhất quán với kéo clip trên hàng. Ghi ngày 2026-11-10.

### [Thấp] Hút đầu clip ở tốc độ khác 1 có thể hở dưới một bước lưới

Đầu clip bị engine làm tròn theo lưới tốc độ, nên khi hút vào mép clip trước vẫn có thể hở tới khoảng 11 ms trong khi đường báo hiệu vẽ như đã khít (`crates/gpufx-editor/src/timeline/snap.rs`, `lands`). Nếu mép đó trùng biên khung thì khung đó không có clip nào. Cần quyết định có chấp nhận không hay chỉ hút khi lưới đủ nhỏ. Ghi ngày 2026-11-10.

### [Thấp] Kéo clip tới mép timeline không tự cuộn

Khi kéo clip hoặc cạnh trim tới mép trái/phải của vùng track, view đứng yên nên không kéo được tới phần đang ngoài màn hình; phải thả, cuộn rồi kéo lại (`crates/gpufx-editor/src/ui.rs`, `handle_tracks`). Ghi ngày 2026-11-09.

### [Thấp] Vị trí thả clip chưa làm tròn theo khung xuất

Thời điểm thả và trim lấy theo điểm ảnh rồi đổi ra tick, không làm tròn về mốc khung của `output.frame_rate` (`crates/gpufx-editor/src/timeline/drag.rs`, `drag_command`). Clip có thể bắt đầu giữa hai khung. Cần quyết định trước khi xuất video. Ghi ngày 2026-11-09.

### [Thấp] Khung đầu tiên trên device mới vẫn ra trễ khoảng 1 giây vì dựng pipeline

`external/FFmpegGpuFilter/crates/gpufx-core/src/convert.rs:354` dựng pipeline chuyển đổi khung GPU (`to_rgba_gpu`) ở lần dùng đầu của mỗi `GpuContext`, mất khoảng 970 ms (đo 2026-11-09). Việc này đã nằm ngoài cổng submit nên UI vẫn present được (cổng giữ tối đa khoảng 13 ms), nhưng khung đầu tiên vẫn hiện sau khoảng 1,1 giây. Nên làm nếu muốn hình đầu ra nhanh hơn: dựng sẵn lúc khởi tạo device ở luồng nền, hoặc cache pipeline. Ghi ngày 2026-11-09.

### [Thấp] Lỗi wgpu của luồng UI chỉ hiện chớp qua ở dòng preview

`crates/d3d12-backend/src/gpu.rs` giờ giữ lỗi theo từng luồng (wgpu gọi handler trên luồng gây lỗi), nên lỗi của luồng UI không còn làm hỏng frame hay export. `crates/gpufx-editor/src/window.rs` (`collect_preview`) chỉ đưa lỗi của luồng UI vào `preview_error`, và frame preview kế tiếp ghi đè nó. Nên làm vì lỗi UI thật có thể trôi mất; nên có chỗ hiển thị riêng. Ghi ngày 2026-11-09.

### [Thấp] Tua qua ranh giới clip đóng decoder

`crates/engine/src/render.rs:342`: `retain` đóng decoder của clip không dùng ở frame hiện tại, nên tua qua lại giữa hai clip phải mở lại file và decode lại từ keyframe. Nên làm vì scrub qua điểm nối bị khựng. Ghi ngày 2026-11-09.

### [Thấp] Thiết bị không phải 48 kHz F32 bị từ chối, chưa có resample

`crates/gpufx-editor/src/playback/plan.rs`, `choose_format`: thiết bị không có 48 kHz float thì không phát tiếng, chỉ chạy đồng hồ bằng timer và báo lý do ở thanh trạng thái. Nên làm vì máy dùng mix format 44,1 kHz hoặc 24-bit sẽ không nghe được gì. Ghi ngày 2026-11-09.

### [Thấp] Mở thiết bị âm thanh trên luồng UI làm khựng lần bấm Space đầu tiên

`crates/gpufx-editor/src/window.rs`, `apply_transport`: `Playback::open` chạy ngay trên luồng UI, đo được 100 đến 330 ms (2026-11-09). `cpal::Stream` của WASAPI là `Send` nên mở được trên luồng nền như các dialog. Nên làm vì lần bấm Space đầu tiên làm UI đứng trong khoảng đó. Ghi ngày 2026-11-09.

### [Thấp] Đổi thiết bị mặc định làm dừng phát kèm lỗi, kể cả lúc đang rảnh

`crates/gpufx-editor/src/playback/device.rs`, error callback của stream: thiết bị mặc định đổi thì stream báo lỗi, `Playback` bị bỏ và thanh trạng thái hiện lỗi dù đang không phát. Nên làm vì cắm tai nghe là thao tác thường ngày, không phải lỗi. Ghi ngày 2026-11-09.

### [Thấp] Seek không có prefill, decoder nguội có thể gây giật

`crates/gpufx-editor/src/playback/thread.rs`, `PreparingThread::seek`: gate vẫn mở khi seek, nên decoder nguội phải đuổi kịp trong lúc đang phát. Bài `measure_silence_with_a_slow_source` chỉ đo bằng nguồn giả; cần nghe thử trên media thật để quyết định có cần đóng gate tới khi đủ lead không. Ghi ngày 2026-11-09.

### [Thấp] Project thiếu file nguồn hoặc thiếu package không mở được

`crates/gpufx-editor/src/project_file.rs`, `parse_project`: mở project chạy `validate` đầy đủ nên một file nguồn bị di chuyển làm cả project bị từ chối, người dùng không có cách trỏ lại đường dẫn. Nên làm vì media hay bị đổi thư mục; cần hộp thoại định vị lại file khi mở. Ghi ngày 2026-11-09.

### [Thấp] Quay undo về đúng trạng thái đã lưu vẫn tính là chưa lưu

`crates/gpufx-editor/src/editor.rs`, `is_dirty` so số revision, mà undo cũng tăng revision, nên undo về đúng bản đã lưu vẫn hỏi lưu khi đóng. Nên làm nếu cảnh báo thừa gây khó chịu. Ghi ngày 2026-11-09.

### [Thấp] Chế độ timer không có thiết bị âm thanh không bao giờ thử lại

`crates/gpufx-editor/src/playback/device.rs:37`: khi không mở được thiết bị thì clock chạy theo timer, và thiết bị không được thử lại cho tới lần mở lại `Playback`. Sửa kèm chú thích "stays until a device opens" ở `crates/gpufx-editor/src/editor.rs` cho đúng hành vi. Nên làm vì cắm tai nghe vào giữa chừng vẫn không có tiếng. Ghi ngày 2026-11-09.

### [Thấp] Bản render giữ lại khi đổi tên thất bại không được dọn

`crates/d3d12-backend/src/export.rs:128`: file đích bị khoá thì mỗi lần xuất lại để thêm một file `*.tmp.*` đầy đủ, không có gì dọn. Nếu `out` đổi tên xong mà file hash lỗi thì báo thất bại dù đích đã bị thay. Nên thử lại hoặc kiểm quyền ghi trước khi render. Ghi ngày 2026-11-09.

### [Thấp] Video không ghi độ dài mượn độ dài của container

`crates/d3d12-backend/src/probe.rs:66`: luồng video không ghi độ dài sẽ lấy độ dài container. Với mkv có video 1 s và audio 3 s thì container là 3 s, nên 2 s cuối clip giữ nguyên khung cuối. Ghi ngày 2026-11-09.

### [Thấp] Probe không có interrupt callback

`crates/d3d12-backend/src/probe.rs`: `avformat_open_input` và `avformat_find_stream_info` không có interrupt callback. Ổ mạng chết làm một lượt nạp chạy mãi và chặn các yêu cầu khác cho tới khi đóng app. Nên cân nhắc một chỗ chạy riêng cho lượt nạp và hộp thoại, tách khỏi nhau. Ghi ngày 2026-11-09.

### [Thấp] Khung UI có thể đói khi hiệu ứng nặng giữ cổng submit

`crates/gpufx-editor/src/presenter.rs`: UI chỉ thăm dò `try_lock_submits` mỗi 8 ms, nên khi một hiệu ứng nặng giữ cổng liên tục nó có thể không bao giờ lọt vào; các cú nhấp xếp hàng cho tới khi lọt. Ghi ngày 2026-11-09.


### [Vừa] Hiệu ứng làm đổi kích thước ảnh đầu ra bị từ chối ngay khung đầu

`crates/d3d12-backend/src/compositor.rs`: hiệu ứng như `scale` với `w`, `h` khác kích thước project (160x90 trong ảnh 320x180) bị gpufx từ chối, kể cả sau khi dựng lại graph, nên preview báo lỗi và hiệu ứng này chưa dùng được. Cần quyết định co ảnh về kích thước project hay ẩn các tham số đó. Ghi ngày 2026-11-09.

### [Thấp] Nhánh dựng lại graph của transition chưa có test

`crates/d3d12-backend/src/compositor.rs` (`needs_rebuild`): chưa có gói transition nào dùng size function, nên test GPU chỉ phủ đường cập nhật tại chỗ. Nhánh dựng lại dùng chung logic với clip effect. Ghi ngày 2026-11-09.

### [Thấp] Thư viện không đánh dấu file đã mất và không có nút gỡ

`crates/gpufx-editor/src/media.rs`, `crates/gpufx-editor/src/ui/left_panel.rs`: file bị xoá khỏi đĩa vẫn còn trong lưới, bấm vẫn thêm clip, lỗi chỉ lộ ở preview hoặc khi xuất. Ghi ngày 2026-11-09.

### [Thấp] Nhập video từ tab Âm thanh thì mục nằm ở tab Phương tiện

`crates/gpufx-editor/src/media.rs:36-42`: `audio_only` chỉ lọc hộp thoại, người dùng ở tab Âm thanh không thấy mục vừa nhập. Ghi ngày 2026-11-09.

### [Thấp] Lưới thư viện dựng lại toàn bộ mỗi khung

`crates/gpufx-editor/src/ui/left_panel.rs:71,83`: clone danh sách và `to_lowercase` mỗi khung, lưới chưa dùng `show_rows`. Thư viện vài trăm file sẽ tốn thời gian khung. Ghi ngày 2026-11-09.

### [Thấp] Đường dẫn cài đặt chỉ chạy trên Windows

`crates/gpufx-editor/src/settings.rs`, `settings_file`: lấy thư mục từ biến `APPDATA`. Khi làm bản Linux phải có đường dẫn cài đặt riêng (`XDG_CONFIG_HOME`), nếu không app không lưu được cài đặt. Ghi ngày 2026-11-09.

### [Thấp] Dữ liệu mức âm thanh chưa có cache trên đĩa

`crates/gpufx-editor/src/visuals/mod.rs:1-8`: cache mức âm chỉ nằm trong bộ nhớ, nên mỗi lần mở lại project phải đọc lại toàn bộ tiếng của từng file. Nên làm vì file dài tốn nhiều phút mỗi phiên. Ghi ngày 2026-11-09.

### [Thấp] Thumbnail bỏ qua alpha của nguồn

`crates/d3d12-backend/src/thumbnail.rs` (`convert_kept`): ma trận màu, range, HDR và xoay đã theo khung, nhưng nguồn video có alpha chưa được xử lý riêng (ra RGBA của swscale, ô trong suốt không có nền ô cờ như preview). Nên làm khi editor nhận video có alpha. Ghi ngày 2026-11-09, cập nhật 2026-11-16.

### [Thấp] Display matrix có lật hoặc góc lẻ chỉ được xoay gần đúng

`crates/d3d12-backend/src/orientation.rs` (`stream_turns`) chỉ lấy góc xoay của display matrix, làm tròn về bội 90 độ và bỏ phần lật gương (chỉ in cảnh báo ra stderr). Video điện thoại thường chỉ có 0/90/180/270 nên đủ dùng; file đã lật (camera trước của vài app) sẽ hiện không lật. Xoay làm ngay sau scale: scale đưa ảnh về kích thước đã xoay rồi `turn_effect` chỉ đổi chỗ texel, không lấy mẫu lại lần hai. Ghi ngày 2026-11-16.

### [Thấp] Tone map HDR cố định, chưa có tuỳ chọn và chưa có xuất HDR

Nguồn PQ/HLG được đưa về SDR BT.709 bằng BT.2390 tới 203 cd/m2, đường cong chạy trên 0,75 max(R,G,B) + 0,25 độ sáng (`external/FFmpegGpuFilter/crates/gpufx-core/src/hdr.rs`), đỉnh lấy từ MaxCLL hoặc mastering display của từng khung (`crates/d3d12-backend/src/decoder.rs`, `frame_peak_nits`), kẹp trong 400..10000, mặc định 1000 cd/m2. Chưa có tuỳ chọn cho người dùng (đỉnh, độ sáng trắng), Dolby Vision profile 5 (IPT) không được nhận ra và sẽ ra màu sai, và chưa xuất được HDR. Màu sau tone map mới được kiểm bằng số; cần người dùng xem bằng mắt với video HDR thật của điện thoại. Ghi ngày 2026-11-16.

### [Thấp] Worker thumbnail có thể kẹt trên ổ mạng chết

`crates/d3d12-backend/src/thumbnail.rs:102` và `crates/d3d12-backend/src/audio.rs:168` (`avformat_open_input`): không có interrupt callback nên worker kẹt tới khi đóng app, chỉ `cancelled` giữa các gói là dừng được. Nên làm vì một ổ mạng chết chiếm hết worker và thumbnail của mọi file khác đứng lại. Ghi ngày 2026-11-09.

### [Thấp] Nguồn đang đọc mức âm chặn nguồn hiện trên màn hình

`crates/gpufx-editor/src/visuals/worker.rs:255` (`run_worker`, nhánh `Lane::Audio`): chỉ có một worker audio và job đã chạy không nhường chỗ, nên file dài đã cuộn khỏi màn hình làm chậm bars của file đang nhìn. Muốn nhường phải huỷ rồi đọc lại từ đầu và theo dõi nguồn nào đang được vẽ, không đơn giản nên chưa làm. Ghi ngày 2026-11-09.

### [Thấp] Hiện lại track ẩn có file thiếu rồi lưu thì project mở lên bị SourceNotFound

`crates/engine/src/edit.rs:128-129` (`AcceptAll`) và `crates/gpufx-editor/src/project_file.rs:99,119`: track ẩn được bỏ qua khi kiểm file nguồn, nên bật hiện lại track có file đã mất vẫn được chấp nhận. Lưu xong, lần mở sau project bị từ chối với SourceNotFound. Cần quyết định: cảnh báo khi bật hiện, hoặc cho mở project và tự ẩn track có file thiếu. Ghi ngày 2026-11-09.

### [Thấp] Mất ổ dưới 5 giây hoặc trong lúc phát để lại Tile::Failed

`crates/gpufx-editor/src/visuals/mod.rs:38,377-383`: ổ bị rút ngắn (dưới 5 giây) hoặc mất đúng lúc đang phát thì ô thumbnail/mức âm chuyển sang `Tile::Failed` và không được thử lại. Nên thử lại như trường hợp mất ổ lâu hơn. Ghi ngày 2026-11-09.

### [Thấp] Đọc peaks ở chế độ tạm dừng giữ file mở trong lúc phát hoặc xuất

`crates/gpufx-editor/src/visuals/worker.rs:338-348`: lượt đọc peaks đã bắt đầu lúc tạm dừng vẫn giữ file nguồn mở khi người dùng bấm phát hoặc xuất, nên có thể tranh chấp tài nguyên với decoder. Nên huỷ hoặc nhả file khi phát hoặc xuất bắt đầu. Ghi ngày 2026-11-09.

### [Thấp] Bản dựng cũ âm thầm bỏ `hidden`/`locked` và xuất cả track bị ẩn

`crates/engine/src/project.rs:74,78` (`locked`, `hidden`): phiên bản project vẫn là 2 và `Track` không có `deny_unknown_fields`, nên bản dựng cũ mở project mới sẽ bỏ qua hai trường này không báo gì, rồi xuất luôn track đã ẩn. Nên tăng phiên bản project hoặc cho bản cũ từ chối trường lạ. Ghi ngày 2026-11-09.

### [Thấp] `window.fullscreen()` đọc cờ ý định của winit, không phải trạng thái của hệ điều hành

`crates/gpufx-editor/src/window.rs:456`: `window.fullscreen()` trả về chế độ winit được yêu cầu chứ không phải trạng thái thật của cửa sổ, nên Win+mũi tên hoặc đổi màn hình có thể để editor tin là vẫn fullscreen và các panel vẫn ẩn. Cần thử tay trên máy thật rồi mới quyết định có theo dõi trạng thái hệ điều hành hay không. Ghi ngày 2026-11-09.


### [Thấp] Editor chết giữa lúc xuất để lại file tạm

`crates/gpufx-editor/src/export/child.rs:95`: job object giết `gpufx-render` ngay khi editor crash, nên file `*.tmp.mp4` cạnh file đích và project tạm `gpufx-export.*.tmp.json` trong thư mục temp còn lại. Nên dọn ở lần mở editor sau, chỉ xoá file có PID không còn sống. Đóng app lúc đang xuất cũng chỉ chờ 2 s (`crates/gpufx-editor/src/export.rs:29,141`), nên một lần huỷ chậm trên renderer thật có thể để lại đúng các file đó; chưa đo. Ghi ngày 2026-11-09.


### [Thấp] Chưa kiểm chứng việc cô lập khi GPU reset bằng TDR cưỡng bức

`crates/gpufx-editor/src/export.rs:1`: việc tách export sang tiến trình con mới chứng minh được là crash trong tiến trình con không kéo editor chết. Một lần reset adapter có thể ảnh hưởng nhiều tiến trình cùng lúc, và `crates/gpufx-editor/src/window.rs:711-714` thoát app khi redraw lỗi (gọi ở `window.rs:758`), nên một TDR trong lúc xuất vẫn có thể đóng editor. Nên thử bằng TDR cưỡng bức trên máy thật rồi quyết định có giữ app sống khi mất device hay không. Ghi ngày 2026-11-09.

### [Thấp] Server MCP bị kill giữa lúc xuất để lại project tạm

`crates/gpufx-editor/src/export/child.rs:72` (`TemporaryProject`): tiến trình con tự dừng sạch khi stdin đóng và không để lại file video tạm, nhưng project tạm `gpufx-export.*.tmp.json` trong thư mục temp thì không ai xoá khi server MCP không cửa sổ (`gpufx-editor --mcp-headless`) chết. Tiến trình con kẹt quá hạn 30 s (`crates/gpufx-render/src/main.rs:24,119`) tự thoát bằng `process::exit`, nên còn để lại cả file `*.tmp.mp4` cạnh file đích. Nên dọn chung với việc dọn file tạm của editor. Ghi ngày 2026-11-09.

### [Thấp] Tắt server MCP lúc đang chạy tool có thể chặn UI 1 giây

`crates/gpufx-editor/src/mcp/http.rs` (`Drop` của `McpHttpServer`): runtime HTTP chưa dừng kịp thì UI chờ tới 1 s rồi bỏ đi, và bật lại ngay sau đó có thể báo cổng đang bận. Nên thử lại khi bật hoặc báo là chờ một chút. Ghi ngày 2026-11-09, cập nhật 2026-12-01 khi bỏ pipe.

### [Thấp] Tool MCP chờ cửa sổ không có timeout

`crates/gpufx-editor/src/mcp/session.rs` (`WindowSession::ask`): chờ luồng UI trả lời vô hạn, nên cửa sổ treo thì tool của agent cũng treo theo. Nên có hạn chờ và trả `no_app`, nhưng phải trừ đủ thời gian cho một lần chụp dài. Ghi ngày 2026-11-09.

### [Thấp] Hai chương trình tranh nhau file khoá thì cửa sổ vẫn cho sửa

`crates/gpufx-editor/src/window.rs:585` (`sync_project_paths`): nếu không lấy được khoá sau khi project đã đổi (ca hiếm, vì lúc mở đã kiểm trước) thì chỉ hiện thông báo, cửa sổ vẫn sửa và lưu được. Open từ giao diện cũng đi qua nhánh này, nên project đã được thay rồi mới biết khoá thất bại. Nên chuyển sang chỉ đọc hoặc bỏ project nếu ca này gặp thật. Ghi ngày 2026-11-09.

### [Vừa] MCP chưa được thử với cửa sổ thật

`crates/gpufx-editor/src/window.rs` (`serve_agent`): test đã đi qua HTTP thật (client MCP tự viết), `WindowSession`, `EditorState` và luồng preview thật, nhưng không có cửa sổ winit. Cửa sổ File > MCP server, dấu báo trên thanh trên, lệnh tới khi cửa sổ thu nhỏ, preview cập nhật sau lệnh agent và Claude Code nối thật mới chỉ thử được bằng tay. Ghi ngày 2026-11-09, cập nhật 2026-12-01.

### [Thấp] So file cùng một đích qua admin share không nhận ra

`crates/d3d12-backend/src/export.rs:87` (`same_file`): `\\localhost\c$\m\a.mp4` không trùng `C:\m\a.mp4` sau `canonicalize`, nên kiểm tra ghi đè file nguồn bị vượt. Cần quyền vào admin share nên khó gặp; chặn triệt để thì so volume serial và file ID. Ghi ngày 2026-11-09.

### [Thấp] Capture xếp hàng trước khi luồng preview chết vẫn treo

`crates/gpufx-editor/src/preview/worker.rs:167`: task vào queue trong lúc `make()` đang chạy rồi `make()` panic thì không được trả lời, `PendingFrame::finish` (`crates/gpufx-editor/src/agent/run.rs:57`) chặn luồng session của server MCP tới khi worker bị drop. Nên xả queue khi luồng thoát, ví dụ bằng guard trong closure spawn. Ghi ngày 2026-11-09.

### [Thấp] Đoạn ghép không căn pha mỗi 1,4 giây trong bộ giãn tiếng

`crates/engine/src/stretch.rs:39` đặt mỗi 64 grain một grain không căn với grain trước, để tua chỉ phải dựng lại tối đa 1,4 giây. Đo sine với RMS cửa sổ 256 mẫu: trước khi xử lý, hụt tới 18 dB tại đó (110 Hz ở 4x, phổ biến 2 đến 10 dB); `apply_join_gain` bù lại nhưng trần gain chỉ là 2, vì một gain chung cho mọi tần số sẽ làm thành phần không bị triệt tiêu to vọt lên (`a_key_join_on_cancelling_bass_does_not_burst_what_did_not_cancel`). Với trần này còn tối đa 4,7 dB ở 0,5x, 0,1x, 2x, test `a_key_grain_does_not_dip_the_level` giữ ngưỡng 6 dB. Ở 110 Hz 4x, trước khi hạ trần đo được 8,2 dB, theo review là do tín hiệu đổi pha gần 166 độ trong khoảng 80 mẫu chứ không phải thiếu năng lượng. Key grain nằm trong 21 ms cuối file có thể bị nâng thêm tới 3 dB vì bù biên cộng với gain ghép (`crates/engine/src/stretch.rs:173`, suy từ đọc code). Còn lại là một chỗ nhảy pha, nghe như tiếng nhấp nhẹ ở âm liên tục. Chưa nghe thử trên nhạc thật; nếu lộ rõ thì tăng khoảng hoặc giữ vị trí grain xuyên suốt clip. Ghi ngày 2026-11-10.

### [Thấp] Cắt đuôi và transition không giới hạn theo độ dài nguồn

`crates/gpufx-editor/src/timeline/drag.rs:81-87`: kéo cuối clip và thêm transition chỉ bị chặn bởi clip kế bên, không bị chặn bởi độ dài nguồn, vì project không lưu độ dài đó. Ở tốc độ cao ảnh hưởng nhân lên (10x đọc quá nguồn gấp 10 lần), nên phần thiếu phát ra im lặng hoặc ảnh đứng mà không có báo gì. Cần lưu độ dài nguồn vào project hoặc tra từ thư viện media khi sửa. Ghi ngày 2026-11-10.

### [Thấp] Grain cuối của clip tua có thể đọc quá điểm ra

`crates/engine/src/audio_schedule.rs:18`: grain cuối đọc quanh vị trí danh nghĩa nên có thể lấy tiếng quá `source_end` của clip tới khoảng 192 ms ở 10x. Bản sửa mức tiếng đầu/cuối chỉ biết ranh giới của file, không biết điểm ra của clip, và chặn theo clip còn phải tính cả cửa sổ transition. Đáng làm khi có âm khác ngay sau điểm ra. Ghi ngày 2026-11-10.

### [Thấp] Tách hoặc cắt clip đang tua có một mẫu lệch vị trí nguồn tiếng

Ở tốc độ khác 1, sau khi tách, vị trí âm danh nghĩa của nửa sau khác tối đa 1 mẫu (dưới 21 µs) so với trước khi tách, và chuỗi grain bắt đầu lại ở chỗ cắt (`crates/engine/src/edit.rs` `cut_keeps_samples`). Vị trí khung hình vẫn chính xác. Không ảnh hưởng thời lượng hay đồng bộ. Ghi ngày 2026-11-10.

### [Thấp] Nút reset trong panel Clip vẫn sáng khi không đi được đâu

`crates/gpufx-editor/src/ui/inspector.rs:104`: nút reset của Start of video và Duration of video vẫn bấm được khi clip kế tiếp đã sát cạnh hoặc clip có transition ở cạnh đó, bấm thì không đổi gì hoặc bị từ chối. Không hại dữ liệu; nên tính trạng thái nút từ giới hạn thật (`clamp_source_in`, `clamp_trim`). Clip trên track audio lấy tiếng từ file video cũng chưa có reset độ dài, vì thư viện chỉ giữ độ dài hình. Ghi ngày 2026-11-10.

### [Thấp] Thả file có cả hình và tiếng lên track audio xử lý khác nhau theo nguồn

`crates/gpufx-editor/src/editor.rs` `drop_media`: thả từ thư viện bị từ chối vì mục thư viện mang loại Video, còn thả từ Explorer thì nhận và lấy tiếng (`add_dropped_file`). Nên thống nhất, vì cùng một file mà kết quả khác nhau. Ghi ngày 2026-11-10.

### [Thấp] Giới hạn cứng của overlay làm méo hình trong im lặng khi hình dạng cực đoan

`crates/d3d12-backend/src/compositor.rs:468-470` (`place`): `set_param` của overlay kẹp giá trị theo manifest (`height` trên 1000, `scale` dưới 0,01), không báo lỗi, nên một placement cực đoan cho ra hình bị méo hoặc sai kích thước mà không ai biết. Chỉ gặp khi clip rất dẹt hoặc rất cao đặt ở khung rất khác hình dạng. Nên kiểm trước khi gọi `set_param` và trả lỗi hoặc ghi cảnh báo. Ghi ngày 2026-11-10.

### [Thấp] Khung đỏ quá nhỏ thì các tay nắm che mất thân khung

`crates/gpufx-editor/src/ui/placement.rs:11,177-181`: vùng bắt chuột của tay nắm là 14 px (`GRIP_HIT_SIZE`), nên khi khung nhỏ hơn khoảng 28 px thì các vùng này phủ kín thân và không còn chỗ để kéo di chuyển cho tới khi phóng to khung lên. Nên thu vùng bắt của tay nắm theo cỡ khung, hoặc nhận kéo thân bằng phím hay bằng ô trong inspector. Ghi ngày 2026-11-10.

### [Thấp] Hình nguồn bị lấy mẫu hai lần khi phóng to

`crates/d3d12-backend/src/compositor.rs:525-531` (`build_clip_graph`) rồi `place` (dòng 461): nguồn được scale về cỡ output trước, sau đó mới overlay lên vị trí. Phóng to nguồn 4K trong project 1080p thì hình bị mềm vì dữ liệu 4K đã mất ở lần scale đầu. Nên scale thẳng về cỡ đích của placement trong một lần khi clip có placement. Ghi ngày 2026-11-10.

### [Thấp] Chưa có tool MCP đặt placement của clip

`crates/gpufx-editor/src/mcp/`: agent không đặt hay xoá được `Clip.placement` (vị trí và cỡ clip trong khung); chỉ người dùng làm được bằng khung đỏ trên player và nút Default ở panel Clip. Nên thêm tool theo mẫu các tool sửa clip khác, dùng `set_placement` của engine. Ghi ngày 2026-11-10.

### [Thấp] Kẹp file trên 60 fps về 60 fps mà người dùng không biết

`crates/gpufx-editor/src/project_file.rs:120`: mở file có `frame_rate` trên 60 fps chỉ ghi stderr, project không bị đánh dấu chưa lưu, nên có thể xuất 60 fps mà không hay. Nên báo ở thanh trạng thái hoặc đánh dấu chưa lưu. CLI `gpufx-render` thì từ chối chính file đó, chờ user chốt có dùng chung cách kẹp không. Ghi ngày 2026-11-10.

### [Thấp] Preview effect co ảnh đầu ra chưa tốt khi package đổi kích thước

`crates/d3d12-backend/src/effect_preview.rs`, hàm `resize_rgba`: nội suy chỉ lấy 2x2 điểm nên thu nhỏ mạnh bị răng cưa, output không vuông bị kéo méo, và nội suy trên alpha thẳng làm viền lem màu. Hiện chỉ package kiểu `scale` đi vào đường này. Nên dùng box filter, premultiply trước khi lọc và letterbox. Ghi ngày 2026-11-10.

### [Thấp] `luma-matte` hiện trong danh sách effect nhưng không có preview

`crates/gpufx-editor/src/packages.rs:21-26` xếp package 1 input vào effect mà không xét số output, còn `crates/d3d12-backend/src/effect_preview.rs` từ chối package có 2 output nên `ffmpeg/luma-matte` sẽ ra ô lỗi. Nên thống nhất: lọc ở `packages.rs`, hoặc render output 0. Chưa kiểm editor có render được package này không. Ghi ngày 2026-11-10.

### [Thấp] Still và loop của preview dùng chung bản ghi lỗi

`crates/gpufx-editor/src/effect_previews/key.rs` `preview_key` không có loại ảnh nên `.attempt` và `.failed` dùng chung cho still và loop: một lần lỗi mỗi loại tính thành hai lần, và loop hỏng chặn cả still. Nên thêm loại vào tên file hoặc nội dung bản ghi. Ghi ngày 2026-11-10.

### [Thấp] Zip có thể đổi trong lúc hộp thoại ghi đè đang mở

`crates/gpufx-editor/src/tasks.rs:330` (`PromptAnswered`) và `install_zip` (`package_import.rs:304`): câu hỏi ghi đè dựa trên lần đọc đầu, còn lần cài thứ hai đọc lại file. Nếu file zip bị thay giữa hai lần thì lần cài thứ hai có thể thay một id khác mà không hỏi. Nên giữ byte đã kiểm hoặc so lại id trước khi ghi đè. Ghi ngày 2026-11-10.

### [Thấp] Preview âm thanh không có waker, bấm Nghe liên tiếp xếp hàng thay vì gộp

`crates/gpufx-editor/src/playback/preview.rs:98` (`run`, nhánh `Command::Play`) và `:73` (`play`): luồng preview không đánh thức cửa sổ, nên icon và lỗi chỉ hiện ở lần nhập kế tiếp; bấm Nghe nhiều lần liên tiếp xếp từng lệnh vào hàng đợi, mỗi lệnh mở lại thiết bị, thay vì chỉ giữ lệnh cuối. Nên cho luồng gọi `request_redraw` khi đổi trạng thái và gộp các `Play` đang chờ về lệnh cuối. Ghi ngày 2026-11-10.

### [Thấp] Gói hỏng ở root đầu bị thư viện bỏ qua nhưng vẫn thắng khi phân giải

`crates/gpufx-editor/src/audio_library.rs:123` (`scan_audio_packs`, bỏ gói hỏng, không thêm vào `seen`) và `crates/d3d12-backend/src/paths.rs:213` (`asset_path`, chỉ bỏ qua root khi thiếu `manifest.json`): gói có manifest hỏng ở root đầu không được liệt kê, nhưng với manifest còn đó thì clip vẫn phân giải vào nó. Khi gói âm thanh đi kèm app, một gói người dùng nhập cùng id sẽ bị che mà không báo. Nên để hai bên cùng một quy tắc: gói hỏng cũng che, kèm báo lỗi, hoặc cùng bỏ qua. Ghi ngày 2026-11-10.

### [Thấp] `probed_duration` còn trong cache sau khi gói bị ghi đè, và mỗi lần Add thêm cả âm thanh vào danh sách phiên

`crates/gpufx-editor/src/media.rs:57` (`probed_duration`) tìm theo nguồn trong danh sách phiên và không biết gói đã bị ghi đè nên giữ độ dài cũ; `crates/gpufx-editor/src/editor.rs:1289` (`place_library_audio`) và `:1308` (`add_probed_library_item`) đưa mục thư viện vào danh sách phiên mỗi lần Add, nên danh sách phiên phình lên theo số lần dùng. Nên bỏ mục cache của gói khi `AudioPackInstalled`, và không thêm âm thanh thư viện vào danh sách phiên. Ghi ngày 2026-11-10.

### [Thấp] Gói đọc clip_time/clip_duration mà có `gpufx_output_size` báo lỗi render từ khung thứ hai

`crates/d3d12-backend/src/compositor.rs:671` (`set_clip_clock`) chạy sau `needs_rebuild` (`:372`), còn `external/FFmpegGpuFilter/crates/gpufx-core/src/runtime.rs:869` tính lại kích thước ra từ tham số: ở khung đầu đồng hồ clip chưa được đặt, từ khung thứ hai `needs_rebuild` thấy kích thước đổi theo đồng hồ và graph dựng lại với đồng hồ cũ nên báo lỗi. Nên đặt đồng hồ clip trước `needs_rebuild`, hoặc cho `needs_rebuild` bỏ qua tham số đồng hồ. Ghi ngày 2026-11-10.

### [Thấp] `clock_params` chỉ so tên tham số, không kiểm kiểu

`crates/d3d12-backend/src/compositor.rs:319` (`set_clip_clock`, dùng kết quả của `clock_params` ở `:291`): gói khai báo `clip_time` hoặc `clip_duration` kiểu expr hoặc enum sẽ lỗi ở mọi khung, `max` khai báo hẹp bị kẹp âm thầm làm đồng hồ dừng sớm, kiểu int mất phần lẻ. Nên kiểm kiểu float khi đọc manifest và báo lỗi rõ khi sai, thay vì lỗi lặp lại mỗi khung hoặc sai lặng lẽ. Ghi ngày 2026-11-10.

### [Thấp] Transition khai báo clip_time/clip_duration: tên bị ẩn nhưng không có đồng hồ

`crates/gpufx-editor/src/params.rs:44`, `crates/gpufx-editor/src/agent/run.rs:125` và `:260` ẩn tên `clip_time`/`clip_duration` khỏi inspector và MCP bất kể vai trò của gói, nhưng `crates/d3d12-backend/src/compositor.rs:602` chỉ cấp đồng hồ cho effect của clip, không cấp cho transition, và `TransitionAdd` không lọc nên giá trị người dùng nhập vẫn được lưu và áp. Kết quả: tham số không thấy được nhưng vẫn chi phối hình. Nên lọc theo vai trò (chỉ ẩn ở effect clip), hoặc cấp đồng hồ cho transition, và để `TransitionAdd` bỏ các tên này. Ghi ngày 2026-11-10.

### [Thấp] Probe alpha là suy đoán một lần cho mỗi graph

`crates/d3d12-backend/src/compositor.rs:800` (`writes_alpha`) probe trên ảnh đen trong suốt, với clock của frame dựng đầu tiên, và kết quả được cache theo khoá không chứa số. Gói bên thứ ba ghi alpha theo tham số hoặc theo thời gian, hay chỉ phủ đục một phần, sẽ bị đoán sai và vùng trong suốt thành khối đặc. Effect vừa di chuyển hình vừa ghi alpha 1 bị cắt theo hình gốc. Probe dùng giá trị keyframe của frame dựng đầu tiên (độ mờ, xoay, tham số effect), không phải giá trị mặc định, nên một clip có keyframe cho ra kết quả probe tuỳ vào khung nào được dựng trước. Nên probe ở giá trị mặc định. Mỗi `ClipKey` có alpha tốn một lần probe chặn thread. Nên làm nếu gói như vậy xuất hiện hoặc timeline có hàng chục sticker: cho manifest khai báo việc giữ alpha. Ghi ngày 2026-11-10.

### [Vừa] Không đặt được keyframe trong nửa cửa sổ transition nằm ngoài clip

`crates/engine/src/edit.rs:739` (`inside_clip`) chỉ cho đặt keyframe trong [0, duration), còn `crates/engine/src/schedule.rs:165` (`sample_at`) cho clip chạy tiếp ngoài đó trong cửa sổ transition: clip giữ nguyên giá trị của keyframe đầu hoặc cuối. Người dùng không keyframe được phần cửa sổ ấy, nên một hiệu ứng như làm mờ dần xuyên qua transition không dựng được bằng keyframe. Nên làm nếu có người cần: cho phép `at` ngoài clip khi nằm trong cửa sổ transition của clip, và sửa `keyframe_times` cùng thanh keyframe trên timeline cho khớp. Ghi ngày 2026-11-10.

### [Thấp] Keyframe tham số float mà hàm kích thước đọc làm dựng lại graph mỗi khung

`crates/d3d12-backend/src/compositor.rs:940` (`needs_rebuild`): tham số float mà `gpufx_output_size` hay hàm kích thước của gói đọc, khi có keyframe thì kích thước ra đổi từng khung và graph bị dựng lại mỗi khung. Nên làm nếu có gói như vậy: tách tham số ảnh hưởng kích thước khỏi tham số được keyframe, hoặc từ chối keyframe cho chúng. Ghi ngày 2026-11-10.

### [Thấp] Kiểm tra project không xét tên và kiểu tham số của keyframe trong file

`crates/engine/src/validate.rs:342` chỉ kiểm thời gian, thứ tự, hữu hạn của keyframe effect; file tay sửa có thể mang keyframe cho tham số không tồn tại hoặc không phải float, và nó bị bỏ qua lặng lẽ khi render. Chỉ lối MCP (`check_keyframe_target`) kiểm tên và kiểu. Nên làm: kiểm theo catalog khi mở file và báo như tham số thường. Ghi ngày 2026-11-10.

### [Thấp] Chưa keyframe được tham số Int, Vec, Color và Enum

`crates/engine/src/keyframe.rs` (`KeyframeTarget::EffectParam`, giá trị `f64`) và `crates/gpufx-editor/src/agent/run.rs` (`check_keyframe_target`) chỉ cho tham số float. Màu và vector là thứ hay cần chuyển động nhất. Nên làm: khoá giá trị thành mảng số và nội suy theo thành phần, màu nội suy trong không gian tuyến tính. Ghi ngày 2026-11-10.

### [Thấp] Thu nhỏ không có mipmap nên ảnh xoay nhấp nháy

`crates/d3d12-backend/src/rotated_place.rs:57` lấy mẫu bilinear từ ảnh gốc. Khi thu nhỏ mạnh, mỗi pixel đích chỉ đọc 4 texel và bỏ qua phần còn lại, nên cạnh và chi tiết mảnh nhấp nháy lúc xoay. Nên làm: dựng mipmap hoặc lấy mẫu nhiều điểm theo hệ số thu nhỏ. Ghi ngày 2026-11-10.

### [Thấp] Timeline sắp xếp và cấp phát danh sách keyframe mỗi khung cho mỗi clip

`crates/gpufx-editor/src/ui/timeline_panel.rs:404` gọi `Clip::keyframe_times` (`crates/engine/src/keyframe.rs`), vốn gom, sắp xếp và bỏ trùng một `Vec` mới ở mỗi lần vẽ của mỗi clip. Vài clip thì không đáng kể, hàng trăm clip có keyframe thì tốn. Nên làm nếu timeline dài gây giật: cache theo revision của project hoặc chỉ tính cho clip đang trong khung nhìn. Ghi ngày 2026-11-10.

### [Thấp] gpufx-text chưa tự ngắt dòng, emoji vẽ bằng màu chữ

`crates/gpufx-text/src/lib.rs` (`layout`, `buffer.set_wrap(Wrap::None)`) chỉ xuống dòng ở ký tự xuống dòng, chưa ngắt theo độ rộng; glyph màu (emoji, `SwashContent::Color`) và `SwashContent::SubpixelMask` ở `draw` chỉ lấy kênh cuối làm độ phủ nên emoji ra một màu của chữ, còn mặt nạ subpixel (ba kênh độ phủ, không có alpha) bị đọc sai kênh; Nên thêm ngắt dòng theo độ rộng hộp và vẽ glyph màu đúng màu. Ghi ngày 2026-11-11.

### [Thấp] Locale của gpufx-text lấy từ `LANG` nên trên Windows gần như luôn là en-US

`crates/gpufx-text/src/lib.rs` (`sys_locale`) chỉ đọc biến `LANG`, mà Windows thường không đặt, nên `FontSystem` luôn nhận `en-US`. cosmic-text dùng locale để chọn font fallback, nên chữ Hán có thể rơi vào font Nhật hoặc Hàn (tự hình khác) thay vì font Trung trên máy người dùng Trung, và ngược lại. Nên đọc locale hệ thống (`GetUserDefaultLocaleName` hoặc crate `sys-locale`), hoặc cho clip chữ khai báo ngôn ngữ. Ghi ngày 2026-11-11.

### [Thấp] Ảnh chữ đi vòng premultiplied → straight u8 → premultiply nên mất chính xác ở alpha thấp

`crates/d3d12-backend/src/still.rs` (`premultiplied_still`) chia màu cho alpha ở u8 để thành straight, rồi GPU nhân lại; ở alpha thấp (mép chữ, bóng mờ) phép chia làm tròn thô nên mép có thể lệch màu hoặc sọc, cộng thêm việc gpufx-text trộn trong không gian sRGB chứ không tuyến tính. Nên upload thẳng ảnh premultiplied (đánh dấu still là premultiplied) và cân nhắc trộn tuyến tính. Ghi ngày 2026-11-11.

### [Thấp] Một `Mutex` toàn cục quanh `FontSystem` làm export và preview vẽ chữ tuần tự

`crates/gpufx-text/src/lib.rs` (`shared`) trả một `Arc<Mutex<TextRasterizer>>` cho mọi compositor, nên preview và export cùng lúc phải chờ nhau mỗi lần đo hoặc vẽ chữ (vẽ chữ lớn tốn hàng trăm ms). Nên tách phần vẽ (mặt nạ, viền, bóng) ra ngoài khoá, hoặc cho mỗi compositor một `FontSystem` dùng chung `fontdb::Database`. Ghi ngày 2026-11-11.

### [Thấp] Cache glyph của `SwashCache` không bao giờ được dọn

`crates/gpufx-text/src/lib.rs` (`draw`, `self.cache.get_image`) giữ ảnh glyph theo cỡ chữ mãi mãi; đổi cỡ chữ hay scale (mỗi bậc 2^(1/4)) thêm một bộ glyph, chữ lớn mỗi glyph tới vài MB. Nên dọn `image_cache` khi vượt một ngưỡng byte, hoặc dùng `get_image_uncached` cho cỡ lớn. Ghi ngày 2026-11-11.

### [Thấp] Chưa kéo thả clip chữ từ thư viện lên timeline

Clip chữ chỉ thêm bằng nút "Thêm chữ" ở tab Chữ (`EditorState::add_text_at_playhead`, `crates/gpufx-editor/src/editor.rs`), đặt ở playhead; ảnh, nhạc và sticker thì kéo thả được lên track (`drop_media`). Nên cho kéo mục chữ mặc định từ tab Chữ thả lên track hoặc vùng trống của timeline, dùng chung đường thêm chữ với nút (chọn track, vị trí đặt theo chỗ thả). Ghi ngày 2026-11-11.

### [Thấp] Dấu file font đọc hai lần và bỏ sót file đổi mà giữ mtime, cùng cỡ

`crates/d3d12-backend/src/compositor.rs:732` lấy `text_font_stamp` làm khoá cache ảnh chữ, rồi `crates/gpufx-text/src/lib.rs:216` (`load_file`) đọc lại dấu đó lần nữa trước khi nạp font. File đổi giữa hai lần đọc (TOCTOU) thì ảnh vẽ bằng font mới bị cất dưới khoá của bản cũ. Dấu chỉ gồm mtime và cỡ, nên chép đè một font khác cùng cỡ mà giữ mtime (vd `robocopy`/`cp -p`) không bị nhận ra. Nên lấy dấu một lần rồi truyền xuống, và cân nhắc thêm hash phần đầu file. Ghi ngày 2026-11-11.

### [Thấp] Face cũ của file font đã đổi không được giải phóng khỏi cache glyph và cache Font

`crates/gpufx-text/src/lib.rs:216` (`load_file`) gỡ face cũ khỏi fontdb khi file đổi, nhưng `FontSystem` của cosmic-text vẫn giữ `Font` đã nạp (theo ID) và `SwashCache` vẫn giữ ảnh glyph của nó; sửa file font nhiều lần trong một phiên làm bộ nhớ chỉ tăng. Tên family riêng theo từng lần nạp đã tránh được việc dùng nhầm match cũ, chỉ còn chuyện bộ nhớ. Nên dựng lại `SwashCache` và gọi cách xoá cache font của cosmic-text (nếu có) khi gỡ face. Ghi ngày 2026-11-11.

### [Thấp] Cờ `no_font` (máy không có font nào) chưa hiện ra UI hay MCP

`crates/gpufx-text/src/lib.rs` `TextImage::no_font` được đặt khi không nạp được font nào, nhưng compositor (`crates/d3d12-backend/src/compositor.rs` `rasterize`) chỉ ghi nhận `missing_family`; inspector và MCP không báo gì, người dùng chỉ thấy chữ biến mất. Nên đưa cờ này lên dòng trạng thái và vào kết quả của `font_list`. Ghi ngày 2026-11-11.

### [Thấp] Font chọn từ file không có trong `font_list`, combo chỉ hiện tên file

`crates/gpufx-editor/src/agent/text.rs:159` (`font_list`) chỉ liệt kê font hệ thống, nên agent không thấy các file font project đang dùng. `crates/gpufx-editor/src/ui/text_inspector.rs:120` hiện file font bằng tên file, không có family thật (`gpufx_text::font_file_family`), nên hai file khó phân biệt. Nên thêm các file đang dùng vào `font_list` (kind `file`) và hiện "Family (tên file)" trong combo. Ghi ngày 2026-11-11.

### [Thấp] Hộp thoại chọn file clip dùng chỉ số track lấy lúc mở

`crates/gpufx-editor/src/tasks.rs:335` (`FileDialog::PickClip { track }`) giữ chỉ số track lấy lúc bấm, rồi còn qua bước probe chạy nền. Project đổi trong lúc đó (agent thêm/xoá track, undo) thì clip có thể vào nhầm track. Hộp thoại chọn font đã được chặn bằng revision; PickClip chưa sửa vì chặn theo revision sẽ bỏ cả lần thêm khi agent chỉ sửa chỗ khác, cần so khớp track theo định danh ổn định thay vì chỉ số. Ghi ngày 2026-11-11.

### [Thấp] Animation chưa lật gương được (scale âm)

`crates/engine/src/keyframe.rs:301-306` nhân thẳng `rect.width *= zoom * stretch[0]`, nên `scaleX`/`scaleY` âm của animation cho bề ngang âm và compositor bỏ không vẽ (`crates/d3d12-backend/src/compositor.rs:978-980`): clip biến mất thay vì lật. Gói CapCut "Flip II" vì vậy dùng `|cos|` (không lật). Cần cho `rect` mang dấu và đảo trục trong shader xoay (`crates/d3d12-backend/src/rotated_place.rs`) để lật gương thật, mở khoá các kiểu lật 3D. Ghi ngày 2026-11-13.

### [Thấp] Karaoke: thời gian từ tự chia theo cue đổi khi cắt clip; mọi bước raster ngay lúc mở

`engine::karaoke::clip_words` chia thời lượng từ 0 tới `cue_end(clip)` (= `source_in` + thời lượng nguồn) khi không có `words`. Cắt đôi một cue thì nửa đầu có `cue_end` mới nên các từ bị dồn lại vào nửa đầu (nửa sau giữ đúng). Nên khi cắt clip có karaoke chưa đặt `words` thì ghi cứng `words` tính từ cue gốc vào cả hai nửa. Thêm: compositor (`crates/d3d12-backend/src/compositor.rs` `open_decoder`) raster mọi bước của cue lúc mở decoder (số từ + 1 ảnh, ảnh trùng kiểu dùng chung cache); cue rất dài nhiều từ thì mở chậm, có thể chuyển sang raster lười theo bước. Ghi ngày 2026-11-14.

### [Thấp] Kiểu phụ đề: max_width chỉ thu nhỏ placement, chưa ngắt dòng; max_lines chưa dùng; font_hint ở UI bị bỏ qua lặng lẽ khi chưa nạp danh sách font

`SubtitleLayout::max_width` (`crates/gpufx-editor/src/text_style_library.rs` `subtitle_placement`) hiện chỉ thu nhỏ bề ngang placement của clip, chữ không được ngắt dòng cho vừa; `max_lines` đọc vào nhưng chưa dùng ở đâu. Nên ngắt dòng theo `max_width` và cắt/co theo `max_lines`. Thêm: phía UI (`EditorState::apply_text_style` và `add_styled_text_at_playhead` trong `crates/gpufx-editor/src/editor.rs`) khi style có `font_hint` mà `available_families()` còn rỗng (chưa quét xong font) thì font bị bỏ qua lặng lẽ, giữ font cũ; MCP đã báo `still loading` (`styled_base`), UI chưa. Nên chặn/báo trạng thái đang nạp hoặc áp lại font khi danh sách sẵn sàng. Ghi ngày 2026-11-13.

### [Thấp] Phụ đề: nhập/đổi kiểu nghìn cue shape đồng bộ trên luồng UI, và ba việc còn lại của phần SRT

`EditorState::subtitle_clips` và `EditorState::subtitle_restyle` (`crates/gpufx-editor/src/editor.rs:1630`, `:1658`) shape chữ từng cue ngay trên luồng UI để tính placement, nên file SRT hoặc track vài nghìn cue làm giao diện đứng hình khi nhập hoặc đổi kiểu. Hướng sửa: cache kết quả shape theo (nội dung, kiểu) vì phần lớn cue cùng kiểu, hoặc chuyển sang task nền như các tác vụ nạp khác. Việc còn lại của phần SRT: (1) kéo thả file `.srt` vào cửa sổ để nhập; (2) nút xuất SRT ở header track phụ đề (hiện chỉ có trong inspector của cue, `crates/gpufx-editor/src/ui/text_inspector.rs`); (3) cue thêm tay vào track phụ đề (`add_text_at_playhead`) chưa nhận kiểu của track. Ghi ngày 2026-11-13.

### [Thấp] Gói gpufx của effect preset bị gỡ ngoài editor thì danh sách animation vẫn báo có

Editor chỉ đọc lại các gói clip-animation (và tìm lại gói effect gpufx của chúng) khi một gói được cài qua editor (`package_installed` ở `crates/gpufx-editor/src/window.rs`). Gói gpufx bị xoá khỏi thư mục ngoài editor thì bảng preset vẫn giữ effect đó và inspector vẫn báo có; lúc render, `prepare_sample` (`crates/engine/src/render.rs`) dựng lại clip không có effect nên clip vẫn hiện, nhưng mỗi frame trong cửa sổ in/out lại thử nạp gói hỏng một lần. Hướng sửa: theo dõi thư mục `packages/gpufx` (hoặc nút đọc lại gói) để quét lại, và nhớ gói nạp hỏng để không thử lại mỗi frame. Ghi ngày 2026-11-14.

### [Vừa] Animation theo ký tự: kiểu sóng lặp (bước 11c) chưa có

`crates/engine/src/per_unit.rs` (`unit_poses`, `staggered_time`) đã có thứ tự `random` theo seed và range selector đủ 6 shape, nhưng preset nhóm `loop` có `stagger` chỉ lệch điểm bắt đầu: đơn vị sau khi hết cửa sổ đứng ở giá trị cuối, không ra sóng chạy vòng. Cần một cách tính lệch pha bọc vòng (vd `phase`: t của đơn vị = (t − place·phase) mod 1) cho `loop`, kèm preset dựng sẵn `wave` và test. Ghi ngày 2026-11-14.

### [Thấp] Ký tự động vẽ trên CPU mỗi frame, chậm hơn ảnh tĩnh

`UnitsPlan::draw` (`crates/gpufx-text/src/units.rs`) ghép coverage các ký tự vào một mask rồi chạy glow/bóng/viền cho cả mask mỗi frame (để khung trước lúc nghỉ khớp ảnh tĩnh). Đo release, 1 dòng 27 ký tự 1080p có viền + bóng + glow, mọi ký tự vừa dịch vừa xoay: ~15 ms/frame (ảnh tĩnh ~9 ms). Ký tự bay xa quá 2 cỡ chữ ngoài ảnh tĩnh vẫn bị cắt (lề tối đa của `margins`). Hướng làm: vẽ mỗi ký tự là một quad trên GPU (coverage làm texture, glow/bóng/viền bằng shader trên mask đã ghép), cần compositor có đường vẽ nhiều quad cho một clip. Ghi ngày 2026-11-14.

### [Thấp] Mỗi frame chữ động tạo một texture mới

`draw_moving` (`crates/d3d12-backend/src/compositor.rs`) upload mỗi frame vào một `Image` mới (frame cũ được thả khi không còn ai giữ, tối đa 2 ảnh mỗi clip). Ghi đè vào cùng texture khi cùng kích thước sẽ bớt tạo/huỷ resource, nhưng phải chờ fence của lần đọc trước. Ghi ngày 2026-11-14.

### [Thấp] Karaoke và animation theo ký tự không chạy cùng nhau

`open_decoder` (`crates/d3d12-backend/src/compositor.rs:1280`): clip chữ có karaoke đi đường bước karaoke và bỏ qua preset per_unit; `UnitsPlan::draw_styled` (`crates/gpufx-text/src/units.rs`) đã tô màu theo từ (mode `scale` dùng nó), nên phần còn thiếu là ghép pose của preset per_unit với pose phóng to của karaoke trong `resolve_frame` và vẽ hộp từ (mode `box`) trên đường này. Ghi ngày 2026-11-14.

### [Thấp] Preset `type` của AVS chưa có con trỏ nhấp nháy

Preset dựng sẵn `typewriter` (`crates/engine/src/clip_animation.rs`, `typewriter_in`) chỉ hiện từng ký tự; bản `type` của AI video studio còn vẽ con trỏ sau ký tự cuối. Cần một lớp vẽ thêm (một vạch theo vị trí ký tự cuối đã hiện) trong `draw_units`. Ghi ngày 2026-11-14.

### [Thấp] build.rs chép DLL FFmpeg vào target/<profile> dùng chung, build lẫn có/không `ffmpeg-gpl` thì DLL bị đổi ngầm

`crates/d3d12-backend/build.rs:31-37` chép DLL FFmpeg vào `target/<profile>`. Build có rồi không có feature `ffmpeg-gpl` vào cùng thư mục `target` thì bộ DLL bị đổi mà không báo gì: đã gặp DLL GPL còn nằm trong `target/debug` làm test CLI `the_lgpl_build_has_no_libx264` (`crates/gpufx-render/tests/cli.rs:128`) hỏng. Nên ghi một file đánh dấu biến thể (lgpl/gpl) cạnh DLL và báo lỗi hoặc chép đè khi lệch, hoặc tách thư mục đích theo biến thể. Ghi ngày 2026-11-16.

### [Thấp] Editor dò encoder trong tiến trình của nó, export chạy ở tiến trình con gpufx-render dò lại nên kết quả có thể lệch

Editor gọi `encoder_available` (`crates/d3d12-backend/src/encoder.rs`) trong tiến trình riêng, còn export chạy ở tiến trình con `gpufx-render` với cache trống và mở encoder lại. Hai lần dò có thể khác nhau (vd phiên NVENC đang bận khi export), nên giao diện có thể báo một encoder dùng được trong khi tiến trình con rơi sang encoder sau hoặc lỗi. Cân nhắc cho tiến trình con báo encoder thực sự đã mở về editor, hoặc truyền kết quả dò cho nó. Ghi ngày 2026-11-16.

### [Thấp] Khôi phục ghi lại ngay bản vừa đọc lên chỗ bản tự lưu gốc

`Autosave::adopt` (`crates/gpufx-editor/src/recovery.rs`) ghi project vừa parse đè lên `project.json` của bản vừa giành. Nếu parse rồi serialize lại làm rơi dữ liệu (trường lạ, phiên bản khác) thì mất bản gốc. Nên giữ bản gốc tới lần tự lưu kế tiếp hoặc chép sang `.orig`. Ghi ngày 2026-11-16.

### [Thấp] Đổi cao độ lên không lọc chống aliasing, và khử nhiễu trễ khoảng 60 ms sau mỗi lần tua

`crates/engine/src/stretch.rs` (`ClipStretch::render`, nhánh `pitch_cents != 0`) lấy mẫu lại tín hiệu WSOLA bằng cubic Catmull-Rom, không lọc thông thấp trước khi bỏ mẫu, nên dịch lên `r` lần thì phần trên `24 kHz / r` gập xuống (giọng nói gần như không có năng lượng ở đó, nhạc thì có). Nên thay bằng nội suy sinc có cửa sổ khi dịch lên. `crates/engine/src/denoise.rs` sau mỗi lần tua hoặc đổi chế độ phải tính trước mẫu đầu tiên: chế độ "giọng nói" hai lượt RNNoise (mỗi lượt 1,5 giây âm thanh), chế độ "chung" đọc khoảng 7 giây nguồn quanh chunk để lấy hồ sơ nhiễu (`PROFILE_SPAN`); khoảng 45-60 ms ở bản release với một clip, phần lớn là giải mã nguồn (`cost_per_second_of_audio` trong `crates/engine/tests/audio_filter.rs`; đổi độ mạnh không tính lại); vài clip cùng khử nhiễu thì cộng dồn và preview có thể hụt tiếng một chút ngay sau khi tua. Nếu thành vấn đề thì tính trước các khối quanh đầu phát trên luồng chuẩn bị. Ghi ngày 2026-11-16.

### [Thấp] Khử nhiễu "giọng nói" còn làm tiếng ồn còn lại "thở" khoảng 1,5 dB mỗi giây

RNNoise trong `crates/engine/src/denoise.rs` (`DenoiseCache::run`) khởi động lại mỗi chunk 1 giây sau 0,5 giây preroll, nên trên nhiễu trắng đều tiếng ồn còn lại cao hơn ở đầu chunk khoảng 1,5 dB (`steady_noise_stays_level_after_general_denoise` in ra số này, chỉ chặn chế độ "chung"). Preroll 1 giây còn 1,23 dB, 2 giây còn 1,13 dB, tốn gấp đôi trở lên nên chưa đổi. Chế độ "chung" đã hết nhờ hồ sơ nhiễu cố định theo vị trí nguồn. Ghi ngày 2026-11-16.

### [Thấp] Khử nhiễu "chung" coi một lần đọc ngắn là hết file

`crates/engine/src/denoise.rs` (`source_end`, gán khi `read_counted` trả ít mẫu hơn yêu cầu) dùng mốc này để cắt thống kê và hồ sơ nhiễu. Nếu nguồn trả đọc ngắn khi chưa hết file (decoder trục trặc giữa chừng) thì các khối sau bị coi là ngoài file, và preview có thể khác export. Nên xác nhận `read_counted` của `crates/d3d12-backend/src/audio.rs` chỉ trả ngắn ở cuối file, hoặc lấy độ dài từ probe. Ghi ngày 2026-11-16.

### [Thấp] Dò nhịp nhập nhằng quãng tám khi nửa nhịp to ngang nhịp chính

`crates/engine/src/beats.rs` (`tempo_period`) chọn chu kỳ có tự tương quan cao nhất, nghiêng về 120 BPM. Click track 100 BPM kèm tiếng ở nửa nhịp to ngang nhịp chính cho ra 200 BPM (mọi nhịp đúng vẫn có, nhưng thêm một nhịp xen giữa); tiếng nửa nhịp bằng nửa độ to thì đúng. Có thể so điểm của T và T/2 theo độ mạnh onset ở pha lẻ, hoặc cho người dùng chọn "nửa tempo / gấp đôi" sau khi dò. Chưa thử trên nhạc thật có sẵn. Ghi ngày 2026-11-16.

### [Vừa] Nhịp theo nguồn: ghi đi vòng qua khoá track, và MCP live xoá stack redo

`set_beats` (`crates/engine/src/edit.rs`) chỉ kiểm khoá track của clip được chọn, còn `poll_beats` (`crates/gpufx-editor/src/editor.rs`) gọi thẳng `set_source_beats` không kiểm khoá: clip cùng file trên track khoá vẫn nhận nhịp, khoá track trong lúc dò cũng không chặn. Cần chốt: nhịp cấp project không chịu khoá (bỏ check ở `set_beats`, MCP, spec) hay từ chối khi có clip của nguồn trên track khoá. Thêm nữa nhánh `Ready` của `beats_detect` live (`crates/gpufx-editor/src/agent/run.rs`) ghi luôn dù đang có redo, khác UI (giữ lại, báo `BeatsKeptForRedo`). Ghi ngày 2026-11-16.

### [Thấp] Project.beats khoá theo chuỗi source: nhịp cũ khi file đổi nội dung, trùng mục, mục mồ côi không gỡ được

`Project.beats` (`crates/engine/src/project.rs`) khoá bằng chuỗi `source`: ghi đè file cùng tên vẫn giữ nhịp cũ; cùng file ghi bằng hai chuỗi (tương đối/tuyệt đối, khác hoa thường) thành hai mục; mục của nguồn hết clip không có đường gỡ (`clip_beats_clear` cần một clip). Nên lưu stamp/hash file trong `ClipBeats` và cân nhắc bỏ giữ mục mồ côi (snapshot undo đã giữ `Arc`). Ngoài ra `clear_beats` huỷ lần dò trước khi biết lệnh gỡ có bị từ chối vì khoá track. Ghi ngày 2026-11-16.

### [Thấp] Cache RAM của decoder phát ngược bỏ khung nằm trên ring khi tua lùi vào cache

`crates/d3d12-backend/src/decoder/reverse.rs` (`take_from_below`, `self.below.drain(first..)`) xoá khỏi `below` mọi khung từ `first` trở lên, kể cả các khung nằm trên khung đích mà ring mới không chứa hết. Tua ngược rồi tua xuôi lại vào đoạn đó thì không còn khung trong cache và phải refill (giải mã lại từ keyframe). Nên chỉ rút phần đưa vào ring, giữ các khung phía trên nếu còn ngân sách. Ghi ngày 2026-11-17.

### [Thấp] Ước lượng byte mỗi khung của decoder phát ngược giả định 4:2:0

`frame_bytes` (`crates/d3d12-backend/src/decoder/reverse.rs`) tính `rộng * cao * 3 / 2`, đúng cho NV12/P010. Nguồn 4:2:2 hoặc 4:4:4 (nếu decoder xuất định dạng đó) tốn gấp 1,33 đến 2 lần, nên ngân sách `RING_BUDGET` và `CACHE_BUDGET` bị ước lượng thấp hơn thực tế cùng mức. Nên lấy hệ số theo định dạng pixel thật của pool. Ghi ngày 2026-11-17.

### [Thấp] Âm thanh clip phát ngược preroll 200 ms cho mọi nguồn

`read_fresh` (`crates/d3d12-backend/src/audio.rs`, quanh dòng 287) seek và preroll 200 ms cho mọi chunk lùi của mọi nguồn, khoảng 1,6 lần giải mã. Preroll chỉ cần để bộ lấy mẫu lại ổn định, nên có thể giới hạn cho nguồn không phải 48 kHz (nguồn 48 kHz không qua resampler). Liên quan mục "Âm thanh clip phát ngược seek một lần mỗi chunk" ở trên. Ghi ngày 2026-11-17.

### [Thấp] Cài gói bọc đọc cả gói vào RAM hai lần

`crates/gpufx-editor/src/gpufx_wrapper_install.rs` đọc toàn bộ zip bọc vào bộ nhớ rồi dựng thêm bản đọc của zip bên trong để kiểm, gói lớn (tới giới hạn vài trăm MiB) tốn RAM gấp đôi. Nên kiểm và giải nén theo stream thẳng vào thư mục staging. Ghi ngày 2026-11-20.

### [Thấp] Đuôi reverb/echo của bộ lọc âm thanh bị cắt ở cuối clip

Chuỗi bộ lọc âm thanh chỉ chạy trong phần âm của clip (`FilterSpan::span` trong `crates/engine/src/audio_schedule.rs`), nên đuôi reverb/echo vượt cuối clip bị cắt đột ngột và chịu fade out của clip. Nếu muốn đuôi tự nhiên cần cho clip phát thêm đuôi sau cuối (kéo dài span, trộn với clip kế tiếp). Ghi ngày 2026-12-11.

### [Thấp] Chống rung: đường phẳng không cắt khung khi clip vừa chống rung vừa xoay

`ClipTransform::cut_rect` (`crates/engine/src/keyframe.rs`) chỉ cắt ảnh chống rung theo hộp của clip khi clip không xoay (phép cắt là hình chữ nhật thẳng), nên ở đường phẳng ảnh đã chống rung có thể tràn ra ngoài hộp khi clip xoay. Đường layer (`crates/engine/src/layer_render.rs`) có cắt. Muốn đồng nhất thì cho đường phẳng cắt theo hộp đã xoay (hoặc dùng mặt nạ). Ghi ngày 2026-12-22.
