# 설계

## 1. 레이어

```
apps/solace-gui ─┐               apps/solace-cli
  tab / dialogs  │                 commands/*
  message_log    │                     │
  theme, widgets │                     │
                 ▼                     ▼
        solace-engine  (SessionHandle 액터, Processor, Connector/Connection 트레이트)
           │            │
           ▼            ▼
      solclient     solace-semp          solace-core (모든 레이어가 사용)
   (FFI, 동적 로딩)  (SEMP v2 REST)      config / template / alias / history / content / filter
```

- **solace-core** 는 I/O 없는 순수 로직이라 OS 와 무관하게 단위 테스트됩니다.
- **solclient** 는 `libloading` 으로 `libsolclient` 를 런타임에 엽니다. 기존 Rust 크레이트
  (`solace-rs`, `rsolace`)는 큐 flow(브라우징/컨슈밍)를 지원하지 않거나 Windows 빌드를 막아서 직접 작성했습니다.
  빌드 시 C SDK·bindgen·libclang 이 필요 없어 세 OS 에서 동일하게 빌드됩니다.
- **solace-engine** 의 `Connector`/`Connection` 트레이트 뒤에 `solclient` 백엔드와 `mock` 백엔드가 있습니다.
  GUI·CLI 는 백엔드를 모릅니다.

## 2. 세션 액터 (탭 1개)

```
UI 스레드 ──cmd(unbounded)──▶ control 스레드 ── flows(open/pause/resume/stop)
                                 │
                                 ├──job──▶ sender 스레드 (send / request / reply 대기)
                                 │
 solClient 컨텍스트 스레드 ──raw(bounded 1024)──▶ processor 스레드 (exclude, JSON 포맷, preview, 검색키)
                                                       │
 UI 스레드 ◀──────────── events(bounded 8192) ◀─────────┘   + request_repaint()
```

- 탭마다 solClient **컨텍스트(I/O 스레드)를 따로** 만듭니다. 한 탭이 느려도 다른 탭 콜백이 막히지 않습니다.
- 송신과 flow 제어가 다른 스레드라, 5초 응답 대기 중에도 Browse 시작/일시정지가 즉시 처리됩니다.
- 송신 목록 일괄 전송(`SessionHandle::send_batch`)은 sender 스레드가 순서대로 처리하고 첫 실패에서 멈춥니다.
  UI 프레임 속도와 무관하고, 본문 치환은 각 메시지를 보내기 직전에 합니다. 탭을 닫거나 재연결하면 중단됩니다.
- UI 는 프레임마다 탭당 최대 4000 이벤트만 반영하고, 남으면 다음 프레임에 이어서 처리합니다.

## 3. UI 통일성

- `theme.rs`: 색·간격·폰트 크기 토큰 한 곳. 다크/라이트 팔레트 동일 구조.
- `widgets.rs`: toolbar, segmented, primary/secondary 버튼, 상태 점, 태그, atomic 체크박스, empty state.
  모든 뷰는 이 위젯만 조합합니다.
- `message_log.rs`: Send/Receive 와 Browse 가 **같은 로그 컴포넌트**(검색 바 → 목록 → 상세)를 씁니다.
- 레이아웃 규칙: 탭 헤더(모드 전환·상태) → 모드 툴바 → 작업 영역 → 로그. 두 모드가 같은 순서를 따릅니다.
- 시스템 CJK 폰트를 폴백으로 등록해 한글 메시지가 모든 OS 에서 표시됩니다.

## 4. 성능 개선 (원본 대비)

| 원본 동작 | 문제 | 개선 |
|---|---|---|
| 브라우저 스레드가 `GetNext(1000)` 무한 루프 | 대기 중에도 폴링 | flow 콜백(push) 방식 |
| 메시지마다 `Invoke` 로 UI 스레드에서 JSON 포맷·정규식 검사 | UI 멈춤 | processor 스레드에서 처리, UI 는 완성된 레코드만 추가 |
| RichTextBox 에 무한정 `AppendText` | 메모리·렌더링 비용 증가 | `MaxRecords` 링 버퍼 + 보이는 행만 그리는 가상 리스트 |
| Pause 시 메모리 버퍼에 계속 적재 | 일시정지 중 메모리 증가 | `solClient_flow_stop` 으로 브로커에서 멈춤 |
| 검색 시 `RichTextBox.Find` 반복 | 큰 로그에서 느림 | 수신 시 1회 만든 소문자 검색키, 신규 레코드는 증분 매칭 |
| Listen reply: UI 스레드에서 5초 블로킹, 공유 `AutoResetEvent` | UI 정지, 경쟁 조건 | sender 스레드에서 요청별 selector flow + 전용 채널 |
| 응답/요청 본문 `Encoding.ASCII` 디코딩 | 한글 깨짐 | SDT stream/map/binary/XML 순으로 UTF-8 디코딩 |
| `$[..]` 정규식·`Random` 을 메시지마다 생성 | 불필요한 할당 | `LazyLock` 정규식 1회 컴파일 |
| 브라우저 팝업마다 세션 생성, 전체가 단일 컨텍스트 공유 | 상호 간섭 | 탭당 세션 1개 + 컨텍스트 1개, flow 다중화 |
| SEMP 큐 조회 1000건 고정 | 큐 누락 | `nextPageUri` 페이지네이션 |
| 큐 목록 조회가 UI 스레드에서 동기 호출 | UI 정지 | 백그라운드 스레드 + 스피너 |
| 로그 파일 동기 기록 | 메시지 폭주 시 지연 | `tracing-appender` non-blocking writer |

채널은 모두 bounded 라 UI 가 처리량을 못 따라가면 back-pressure 가 브로커 flow window 까지 전달됩니다
(메모리가 무한히 늘지 않음).

## 5. 버그 수정 (원본 대비)

- `ExcludePatterns` 상속 조건의 연산자 우선순위 오류(전역 패턴이 없으면 예외) 수정.
- `IndecatedList.Clear()` 후 인덱스 -1 상태에서 `Current` 접근 시 예외 → `History` 로 대체.
- Consume 모드는 exclude 기본값 off: ack 로 삭제된 메시지가 화면에서 조용히 사라지지 않도록.
- Browse 는 브로커 브라우저 flow 의 윈도우가 메시지마다 줄어들어 255건 이후 멈추던 문제를 수정했습니다.
  처리된 메시지 128건마다 `solClient_flow_start` 로 윈도우를 다시 열고(ack 는 하지 않으므로 메시지는 큐에 남음),
  사용자가 Pause 한 동안에는 다시 열지 않습니다. 컨슈머는 같은 경로에서 처리 후 ack 합니다(`FlowHandle::processed`).
- 메시지 전송 실패 문자열이 `"$\"Sending failed...\""` 그대로 출력되던 문제 → 실제 오류 코드·서브코드·설명 표시.

## 6. Browse 스풀 (파일 + 최신 구간 메모리)

```
flow 콜백 ──raw──▶ processor: exclude ─▶ (Format JSON 이면 포맷, FORMATTED 표시) ─▶ SpoolWriter.append
                                                         │ 256건 또는 100 ms 마다 flush
                                                         ▼
UI ◀── Spooled{ [SpoolEntry(40 B) + Arc<Record>] } ── 이벤트 (배치)
         LogStore: 전체 인덱스 + hot window(MaxRecords, HotMaxMB) / 오래된 행은 파일에서 512 B 읽어 미리보기
         상세: 워커가 읽기 + (FORMATTED 아니면) 포맷, 256 KB 까지 그림
         검색: 워커가 hot 은 메모리, 나머지는 세그먼트 순차 스캔 (취소·진행률)
```

- 레코드 형식: 32 바이트 헤더(magic `SPL1`, flags, kind, msg_id, time, 길이들) + destination + correlation + body.
  flags: `FORMATTED`(1), `HAS_MSG_ID`(2), `HAS_CORRELATION`(4).
- 실행별 디렉터리, 세그먼트 롤링, 디스크 예산 초과 시 오래된 세그먼트 삭제 + UI 에 `SpoolEvicted` 통지.
- 검색 매처: ASCII 글자가 없는 검색어는 SIMD `memmem`, 글자 없는 3 바이트 이상 구간이 있으면 그 구간을 `memmem` 으로 찾은 뒤
  대소문자 무시 검증, 그 외 Aho-Corasick. 레코드별 소문자 사본이 없어 메모리가 절반으로 줄었습니다.

### 측정 (Ryzen 5 5600G, release, headless egui CPU 시간, 스풀은 OS 캐시 상태)

`cargo test --release -p solace-gui -- --ignored --nocapture --test-threads=1 perf_`

| 시나리오 | 수집 µs/msg (MB/s) | 상주 메모리 | 목록 프레임 (최신/오래된 행) | 상세 로드 / 프레임 | 검색 (적중 / 미적중) | RSS |
|---|---|---|---|---|---|---|
| 메모리 1 KB × 5만, Format on | 12.7 (80) | 5만 건 | 0.07 / 0.07 ms | 0.9 / 0.08 ms | 11 / 9 ms | 168 MB |
| 스풀 1 KB × 5만, Format on | 13.3 (77) | hot 9 MB | 0.07 / 0.08 ms | 1.0 / 0.09 ms | 19 / 17 ms | 58 MB |
| 스풀 1 KB × 5만, Format off | 2.6 (399) | hot 7 MB | 0.08 / 0.09 ms | 0.9 / 0.10 ms | 13 / 11 ms | 53 MB |
| 메모리 256 KB × 1천, on | 2235 (112) | 1천 건 | 0.07 / 0.07 ms | 29 / 0.30 ms | 16 / 14 ms | 472 MB |
| 스풀 256 KB × 1천, on | 2381 (105) | hot 256 MB | 0.07 / 0.08 ms | 28 / 0.30 ms | 31 / 29 ms | 368 MB |
| 스풀 256 KB × 1천, off | 166 (1510) | hot 250 MB | 0.07 / 0.07 ms | 31 / 0.38 ms | 11 / 9 ms | 342 MB |
| 스풀 1 MB × 200, off | 678 (1476) | hot 200 MB | 0.07 / 0.07 ms | 31 / 0.29 ms | 10 / 8 ms | 295 MB |
| 스풀 1 KB × 100만 (1.5 GB), on | 13.4 (76) | hot 9 MB | 0.07 / 0.08 ms | 1.0 / 0.12 ms | 289 / 291 ms | 111 MB |

- 상세 보기: 이전에는 1 MB 메시지 선택 시 UI 스레드에서 첫 프레임 185 ms, 이후 6.2 ms. 지금은 워커에서 로드(약 30 ms, UI 비차단),
  프레임 0.2~0.4 ms.
- 수집: Format on 에서는 JSON 포맷이 대부분(약 80~110 MB/s). Format off 면 400 MB/s~1.5 GB/s 로 쓰기가 병목이 아닙니다.
- 메모리 모드 1 KB × 5만은 RSS 168 MB, 같은 양을 스풀로 받으면 58 MB. 100만 건(1.5 GB)도 111 MB.
