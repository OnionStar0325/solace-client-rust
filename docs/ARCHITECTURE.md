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
- 메시지 전송 실패 문자열이 `"$\"Sending failed...\""` 그대로 출력되던 문제 → 실제 오류 코드·서브코드·설명 표시.
