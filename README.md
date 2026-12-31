# joons-mimageviewer

Thin, minimal Rust stdio MCP adapter for JOONS 3.0 wrapping `mimageviewer.exe` (CLI launch) and `mimageviewer-mcp.exe` (native stdio MCP server).

`mimageviewer.exe` 실행(CLI)과 `mimageviewer-mcp.exe` 기본 stdio MCP 서버를 감싸는 JOONS 3.0용 경량 Rust stdio MCP 어댑터입니다.

## Design / 구조

- Single binary with minimal dependencies (`serde`, `serde_json`).
- No hardcoded usernames or private paths; paths are resolved from environment variables or standard defaults.
- Relays `tools/list` and `tools/call` transparently over stdio to `mimageviewer-mcp.exe --data-dir <data_dir>`.
- `mimageviewer-mcp.exe`의 `initialize` → `notifications/initialized` → 요청 순서로 통신하고, 응답 수신 후 파이프를 정리합니다.

## Environment Variables / 환경 변수

| Variable | Description / 설명 | Default / 기본값 |
| --- | --- | --- |
| `JOONS_MIMAGEVIEWER_EXE` | Path to `mimageviewer.exe` | `%LOCALAPPDATA%\Programs\RustViewers\mImageViewer\mimageviewer.exe`, else `mimageviewer.exe` on `PATH` |
| `JOONS_MIMAGEVIEWER_MCP_EXE` | Path to `mimageviewer-mcp.exe` | Sibling `mimageviewer-mcp.exe` next to resolved viewer exe |
| `JOONS_MIMAGEVIEWER_DATA_DIR` | Data directory passed to `--data-dir` | Sibling `data` directory next to resolved viewer exe |

## Tools (5) / 제공 도구

- `viewer.status` (read-only): Check existence of `mimageviewer.exe`, `mimageviewer-mcp.exe`, `data_dir`, and `avcodec-61.dll`, plus optional running process check (`check_running`).
- `viewer.open`: Validate `path` exists and spawn `mimageviewer.exe <path>` detached without blocking.
- `viewer.extensions` (read-only): Return the supported image/RAW extensions (35, including 23 camera RAW) and video extensions (7) from mImageViewer `src/folder_tree.rs`.
- `viewer.mcp_list` (read-only): Query `tools/list` from `mimageviewer-mcp.exe --data-dir <data_dir>`.
- `viewer.mcp_call`: Transparently relay `tools/call` (`tool`, optional `arguments`) to `mimageviewer-mcp.exe --data-dir <data_dir>`.

## Build & Test / 빌드 및 테스트

```bash
cargo test
cargo build --release
```

## License

MIT (adapter code). mImageViewer is invoked externally as separate binaries.
