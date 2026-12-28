# Solace Client (Rust)

[OnionStar0325/SolaceClient](https://github.com/OnionStar0325/SolaceClient)(.NET 6 WinForms)를 Rust로 다시 만든
**멀티 OS 데스크톱 + CLI** Solace PubSub+ 클라이언트입니다.

| 항목 | .NET 원본 | 이 프로젝트 |
|---|---|---|
| OS | Windows | Windows / macOS / Linux |
| UI | 단일 폼 + 브라우저 팝업 창 | **접속 세션 = 탭**, 탭마다 *Send / Receive* 와 *Browse* 모드 |
| CLI | `-a -f` 템플릿 전송 | `send` / `request` / `browse` / `consume` / `queues` / `profiles` (기존 `-a -f` 문법 호환) |
| 설정 | `connectioninfo.json`, `aliases.yaml` | 같은 파일 그대로 사용 (+ 선택 키) |

> **AI 생성 소프트웨어** — 이 Rust 변환 버전(코드, 테스트, 설명서)은 AI로 생성되었습니다.
> 운영 환경에 쓰기 전에 직접 검토·시험하십시오.
> *AI-generated software: this Rust conversion (code, tests, manual) was generated with AI. Review and test before production use.*

- 사용 설명서 (영어/한국어, 스크린샷, PDF 출력): **https://onionstar0325.github.io/solace-client-rust/manual/**
  (한글: [?lang=ko](https://onionstar0325.github.io/solace-client-rust/manual/?lang=ko), 영문: [?lang=en](https://onionstar0325.github.io/solace-client-rust/manual/?lang=en), 원본: [docs/manual/index.html](docs/manual/index.html))
- 라이선스: [MIT](LICENSE)

## 구조

```
crates/
  solace-core     설정·템플릿·별칭·히스토리·JSON 포맷·필터 (순수 로직, OS/네트워크 무관)
  solclient       Solace C API(libsolclient) 최소 FFI. 런타임 동적 로딩 → 빌드에 SDK 불필요
  solace-semp     SEMP v2 모니터 API (큐 목록, 요청 시 큐별 컨슈머/브라우저 수 조회, 페이지네이션 지원)
  solace-engine   세션 액터, 메시지 파이프라인, 백엔드(solclient / mock)
  solace-i18n     다국어 UI 문자열: locales/<언어>.json 카탈로그 + 언어 선택
apps/
  solace-cli      CLI  (bin: solace-cli)
  solace-gui      데스크톱 GUI (bin: solace-client)
    theme.rs / widgets.rs   디자인 토큰 + 공용 위젯 (모든 화면이 공유 → UI 통일)
    message_log.rs          두 모드가 같이 쓰는 메시지 로그 컴포넌트
    tab/                    세션 탭, exchange(송/수신) 뷰, 송신 목록, browse 뷰
    dialogs/                새 세션, 큐 선택(SEMP)
examples/                   connectioninfo.json, aliases.yaml, 템플릿 예시
assets/                     앱 아이콘 (원본 SolaceClient의 icon.ico, MIT — assets/README.md)
```

자세한 설계와 성능 개선 내역: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)

## 빌드

Rust 1.89 이상.

```shell
cargo build --release
# target/release/solace-client(.exe)  GUI
# target/release/solace-cli(.exe)     CLI
```

macOS에서 GUI는 wgpu(Metal)로 그립니다(OpenGL은 macOS에서 사용 중단 예정이고 Intel Mac에서 느림). 시작에 실패하면 OpenGL로 다시 시도하며,
`SOLACE_GUI_RENDERER=glow` / `wgpu`로 강제할 수 있습니다. 다른 OS는 OpenGL입니다.

릴리스(`v*` 태그 push, `.github/workflows/release.yml`): Windows zip, Linux tar.gz, macOS(arm64 / x64) tar.gz와 DMG(`Solace Client.app` + `solace-cli`).
다운로드 검증: `SHA256SUMS.txt`, 빌드 출처 `gh attestation verify <파일> -R OnionStar0325/solace-client-rust`.

Linux는 빌드에 별도 개발 패키지가 필요 없습니다(X11/Wayland/xkbcommon을 런타임에 로드).
GUI 실행에는 `libxkbcommon-x11-0`, OpenGL(`libgl1`), 한글 표시용 CJK 폰트(`fonts-nanum` 또는 `fonts-noto-cjk`)가 필요합니다.

```shell
sudo apt-get install -y libxkbcommon-x11-0 libgl1 fonts-nanum   # Ubuntu/Debian
```

### Solace C 라이브러리

빌드에는 필요 없고, **실제 브로커에 접속할 때만** 필요합니다.
[Solace C API](https://solace.com/downloads/)의 공유 라이브러리를 아래 중 한 곳에 둡니다.

| OS | 파일 |
|---|---|
| Windows | `libsolclient.dll` (+ 같은 폴더의 `libcrypto*.dll`, `libssl*.dll`) |
| macOS | `libsolclient.dylib` |
| Linux | `libsolclient.so` |

검색 순서: `--lib` / `SOLCLIENT_LIB` → `connectioninfo.json`의 `SolclientLibrary` → 실행 파일 폴더 → 작업 폴더 → OS 기본 경로(PATH, `LD_LIBRARY_PATH`, `DYLD_LIBRARY_PATH`).
`--lib` / `SOLCLIENT_LIB` / `SolclientLibrary`에는 라이브러리 파일 경로 또는 라이브러리 파일이 있는 폴더(예: C API의 `lib\win-x64`)를 지정할 수 있습니다.
로드에 실패하면 시도한 경로와 OS 오류(예: 의존 DLL 누락 `os error 126`)를 함께 표시합니다.
작업 폴더(실행 파일 폴더가 아닌 곳)에서 라이브러리나 `connectioninfo.json`을 읽으면 경고를 남깁니다. 믿을 수 있는 폴더에서만 실행하십시오.

브로커 없이 써 보려면 `--mock` (프로세스 내 가짜 브로커: `DEV/QUEUE`, `REPLY/DEV/QUEUE`, 1초마다 메시지가 쌓이는 `DEMO/TICKER`).

## 설정

`connectioninfo.json` 검색 순서: `--config` / `SOLACE_CONFIG` → 작업 폴더 → 실행 파일 폴더 → 사용자 설정 폴더
(Windows `%APPDATA%\solace-client`, macOS `~/Library/Application Support/solace-client`, Linux `~/.config/solace-client`).
`aliases.yaml`도 같은 순서로 찾습니다.

보안: 비밀번호는 `connectioninfo.json`에 평문으로 저장됩니다. Linux/macOS에서 앱이 새로 만드는 설정 파일은 소유자만 읽을 수 있고(0600),
로그·스풀 폴더도 소유자 전용(0700)입니다. SEMP가 `http://`이면 관리자 계정이 암호화 없이 전송된다는 경고를 남깁니다. `https://`를 권장합니다.

```json
{
  "ConnInfoList": [
    {
      "Alias": "Local",
      "HostName": "tcp://localhost:55555",
      "VPNName": "default",
      "QueueName": "DEV/QUEUE",
      "UserName": "admin",
      "Password": "admin",
      "SEMPHostName": "http://localhost:8080",
      "ReplyQueueName": "REPLY/DEV/QUEUE"
    }
  ],
  "TimeKeyVariable": "TimeKey",
  "ExcludePatterns": ["\"TESTID\""],
  "MaxRecords": 5000,
  "ReplyTimeoutMs": 5000,
  "RequestTimeoutMs": 5000,
  "SolclientLibrary": "C:/solclient/bin/Win64/libsolclient.dll",
  "SpoolEnabled": true,
  "SpoolMaxMB": 2048,
  "SpoolSegmentMB": 256,
  "HotMaxMB": 256,
  "Collectors": [
    { "Name": "orders", "Patterns": ["\"type\":\\s*\"ORDER\""], "Output": "C:/data/orders.db", "Table": "orders" },
    { "Name": "urgent", "Patterns": ["^URGENT", "\"priority\":\\s*\"HIGH\""], "Output": "C:/data/urgent.jsonl" }
  ]
}
```

- 원본의 단일 접속 형식(`{ "HostName": ... }`)도 읽습니다.
- **다중 호스트**: `HostName`에 쉼표로 여러 호스트를 적으면(최대 7개, 예: `"tcp://a:55555, tcp://b:55555"`)
  접속·재접속 때 순서대로 시도합니다(Solace API의 호스트 목록 장애 조치). CLI `--host`도 같은 형식입니다.
- **IPv4 옥텟 패턴** (`HostName`, `SEMPHostName`): 옥텟에 `숫자-숫자`(범위)와 `숫자,숫자`(개별)를 쓸 수 있습니다.
  `tcp://127.0.0,1.1-3:55555` = `127.0.0.1, 127.0.0.2, 127.0.0.3, 127.0.1.1, 127.0.1.2, 127.0.1.3` 순서(오른쪽 옥텟부터 증가하므로
  앞쪽 옥텟에 좁은 범위, 뒤쪽 옥텟에 넓은 범위를 두는 패턴에 적합). `HostName`은 펼친 결과가 7개를 넘으면 오류, `SEMPHostName`은 32개까지.
  완성된 주소 사이의 쉼표(`10.0.0.1,10.0.0.2`)는 호스트 구분입니다.
- `SEMPHostName`도 쉼표로 여러 개 지정할 수 있습니다(예: HA 쌍의 관리 URL). 연결 실패·HTTP 5xx면 다음 호스트를 시도하고,
  응답한 호스트를 이후 요청의 우선 대상(시작점)으로 사용합니다. HTTP 4xx(인증 실패 등)는 다른 호스트를 시도하지 않고 그대로 오류로 보여 줍니다.
- **재접속 설정** `Reconnect` (전역, 프로필별 `Reconnect` 로 덮어쓰기 가능. 기본값):
  `ConnectTimeoutMs` 10000, `ConnectRetries` 0, `ConnectRetriesPerHost` 0, `ReconnectRetries` 3, `ReconnectRetryWaitMs` 3000.
  재시도 값 -1 = 무제한, 0 = 안 함. 재접속되면 토픽 구독과 큐 플로우(수신·브라우즈)가 자동으로 복구됩니다.
  GUI: 파일 > 설정 > 일반(전역), 연결(프로필 전용 설정 체크).
  ```json
  "Reconnect": { "ConnectRetries": 1, "ReconnectRetries": -1, "ReconnectRetryWaitMs": 3000 }
  ```
- `MaxRecords` 이하 키는 새로 추가된 선택 항목입니다.
- `Spool*`, `HotMaxMB`: 브라우즈 스풀 설정(아래 "Browse 스풀" 참고). `SpoolDir`로 위치를 바꿀 수 있습니다.
- 메시지 변수: `${1}`, `${2}`… (CLI 인자), `${TimeKey}` (`yyyyMMddHHmmssfffffff`), `$[1,2,3]` (무작위 선택).

## GUI

```shell
solace-client                       # 시작 화면에서 프로필 선택
solace-client --open Local --open Staging      # 탭 2개로 바로 시작
solace-client --open Local --mode browse       # Browse 모드로 열고 큐 브라우징 자동 시작
solace-client --open Local --topics "orders/>, alerts/*"   # Browse 모드에서 토픽 모니터링 자동 시작
solace-client --mock                # 브로커 없이 체험
```

- **탭 = 접속 세션.** 탭마다 독립된 세션/스레드/solClient 컨텍스트를 가집니다.
- **파일 > 설정…** (설정 파일이 없으면 *설정 파일 만들기…*): `connectioninfo.json`을 만들거나 편집합니다.
  - **연결**(추가/복사/삭제, 접속 정보, 프로필별 타임 키·제외), **일반**(전역 타임 키·제외, 타임아웃, solClient 경로, 스풀), **수집기**(수집 프리셋).
  - 파일에 적힌 그대로 편집·저장합니다(전역 값을 각 프로필에 복사하지 않음). 저장 전 검증(별칭 중복/빈 값, 정규식, 수집 출력·형식).
  - 열려 있는 탭의 접속 정보가 바뀌면 저장 전에 확인 팝업이 뜹니다. **확인**을 누르면 해당 탭의 연결(브라우즈·수신 플로우, 세션)을
    정리하고 새 설정으로 다시 연결합니다(로그·수집기 초기화). 삭제된 프로필의 탭은 닫힙니다. **취소**를 누르면 저장하지 않습니다.
  - 전역 제외 패턴처럼 상속되는 값이 바뀌어도 해당 탭은 재연결 대상입니다. 일반·스풀 옵션은 이후 여는 탭부터 적용됩니다.
- **송신 / 수신 모드**: 큐/토픽, 발행/요청, Persistent, 인코딩(SDT 스트림 = 원본 호환 / 바이너리),
  응답 대기(응답 대상 큐/토픽), 수신(큐 소비 또는 토픽 구독),
  편집기(JSON 포맷, 이스케이프 제거, 별칭 확장, 히스토리 Alt+↑/↓, Ctrl+Enter 전송).
  본문 입력 칸은 편집 영역을 아래 끝까지 채웁니다. 영역 아래 경계선을 끌면 높이가 바뀌며, 송신 목록을 표시할 때와 숨길 때의 높이를 따로 기억합니다.
  큐/토픽 입력 칸(송신 대상, 응답 대상, 수신, 브라우즈)은 오른쪽 끝을 끌어 너비를 바꿉니다. 두 경계 모두 Tab으로 선택한 뒤 화살표 키로도 조절할 수 있습니다.
- **송신 목록** (송신 / 수신 모드, 편집기 오른쪽): 여러 메시지를 본문 + 대상 + 전송 옵션 단위로 담아 두고 다시 불러오거나 한꺼번에 보냅니다.
  - 담기: 편집기의 *목록에 추가*, 로그 상세 창의 *송신 목록에 추가*(브라우즈 모드 포함), *가져오기…*(JSON 배열 / JSON Lines).
  - *불러오기* 또는 행 더블클릭: 본문·대상·옵션을 편집기로 복원. *갱신*: 선택한 행을 편집기 내용으로 교체.
  - *모두 전송*: 순서대로 전송하고 실패(응답 대기 시간 초과 포함)하면 중단. 항목은 남고 결과가 행마다 표시됩니다.
    중단된 뒤에는 *나머지 전송*으로 아직 보내지 못한 항목만 보냅니다. `${TimeKey}`, `$[1,2,3]`은 항목을 보내는 시점에 치환됩니다.
  - 목록은 탭마다 메모리에만 있습니다. 보관하려면 *내보내기…*로 저장하세요(`.jsonl` = 한 줄에 한 건, 그 외 = JSON 배열, 본문은 평문).
  - 가져오기: 내보낸 항목은 저장된 대상과 옵션을 유지하고, 수집기 JSONL은 `payload`를, 그 외 JSON 값은 그대로 본문으로 써서 현재 대상과 옵션을 적용합니다.
- **브라우즈 모드**: 소스 큐(비파괴 브라우징) 또는 토픽(구독 기반 실시간 모니터링, 쉼표로 여러 개, 와일드카드 `*` `>`),
  일시 정지/재개, 제외(Exclude) 패턴 on/off, JSON 포맷, 수신/제외 카운터, 스풀 보관(Keep spool).
  토픽 모니터링 중 **일시 정지**하면 구독을 해제하므로 그동안 발행된 메시지는 받지 않습니다.
- 두 모드는 같은 메시지 로그(검색·이전/다음 결과·일치 항목만·상세 보기·복사·"메시지로 사용")를 사용합니다.
- 모드를 바꿔도 다른 모드는 백그라운드에서 계속 동작하며, 탭 헤더에 안 읽은 건수가 표시됩니다.

### 수집 필터 (Collectors)

브라우즈(큐/토픽) 중 본문이 정규식 패턴 중 하나라도 일치하는 메시지를 JSON Lines 또는 SQLite 파일에 **추가 적재**합니다.

- 적용 순서: 제외(Exclude) 패턴 → 수집 필터. 일치 여부는 받은 원문으로 판단합니다(패턴이 포맷 여부에 영향받지 않음).
- 저장 본문은 로그에 보이는 것과 같습니다: **JSON 포맷**이 켜져 있으면 포맷된 JSON, 꺼져 있으면 원문(CLI는 `--raw`일 때 원문).
- JSON Lines 행 구분과 포맷된 본문의 줄바꿈에는 OS 기본 개행(Windows CRLF, Linux/macOS LF)을 사용합니다.
  포맷하지 않는 원문 본문은 수신한 바이트 그대로 저장합니다. `connectioninfo.json` 저장과 로그 파일도 OS 개행을 씁니다.
- 형식: `Format`이 없으면 확장자로 결정(`.db` `.sqlite` `.sqlite3` = SQLite, 그 외 = JSON Lines). 파일·테이블이 없으면 만들고, 있으면 이어서 씁니다.
- JSON Lines 한 줄: `{"time","timeMs","msgId","destination","correlationId","collector","payload"}`
- SQLite 테이블(기본 `messages`, `Table`로 변경):
  `id, received_at, received_ms, msg_id, destination, correlation_id, collector, payload` (+ `received_ms` 인덱스, WAL 모드)
  - 배치를 기록할 때마다 WAL을 본 파일에 반영(checkpoint)하므로, 수집 중에도 `.db` 파일 하나만 복사하면 기록된 데이터가 모두 들어 있습니다.
    수집을 멈추면 `-wal` 파일을 비웁니다. 다른 도구가 DB를 읽고 있으면 반영이 다음 배치로 미뤄질 수 있습니다.
  - 본문의 줄바꿈은 `\n` 이스케이프가 아닌 실제 개행 문자로 저장됩니다. 일부 DB 뷰어는 그리드 셀에서 이를 `\n`으로 표시합니다(값 편집기·`sqlite3` CLI에서는 여러 줄로 보임).
- 쓰기는 처리 스레드에서 하며(UI 비차단), SQLite는 512건 또는 100 ms 단위 트랜잭션으로 묶습니다.
- GUI: 브라우즈 툴바의 **수집…**에서 프리셋을 불러오거나 패턴/출력을 입력해 시작·교체·중지하고, **프리셋 저장**으로 설정 파일에 저장합니다.
  실행 중에도 바로 적용되며 툴바에 일치/기록 건수가 표시됩니다. 시작 옵션: `solace-client --open Local --mode browse --collect orders`.
- CLI: `browse` / `consume` / `receive`에서
  `--collect NAME`(프리셋, 반복 가능), `--collect-pattern REGEX`(반복) + `--collect-to PATH` [+ `--collect-table T`].

```shell
solace-cli browse -a Local -q DEV/QUEUE --idle-timeout 5 --collect orders
solace-cli receive -a Local -t 'alerts/>' --collect-pattern '^URGENT' --collect-to alerts.jsonl
sqlite3 C:/data/orders.db "select received_at, json_extract(payload,'$.orderId') from orders order by id desc limit 10"
```

> 수집 파일에는 메시지 본문이 암호화 없이 기록됩니다. 저장 위치와 보존 기간을 관리하십시오.

### Browse 스풀

- 브라우즈로 받은 메시지는 곧바로 스풀 파일(`%LOCALAPPDATA%\solace-client\spool`, Linux `~/.local/share/solace-client/spool`)에 기록됩니다.
  메모리에는 메시지당 40 바이트 인덱스와 최신 구간(`MaxRecords` 건, `HotMaxMB`)만 남습니다.
- **JSON 포맷**이 켜져 있으면 포맷된 본문을 저장하고 레코드에 `FORMATTED` 플래그를 남깁니다.
  꺼져 있으면 원문을 저장하고, 상세 보기에서만 후처리로 포맷합니다(플래그가 있는 레코드는 다시 포맷하지 않음).
- 실행(브라우즈 시작)마다 새 스풀 디렉터리가 생기고 `SpoolSegmentMB` 단위로 나뉩니다. `SpoolMaxMB`를 넘으면 가장 오래된 세그먼트부터 삭제됩니다.
- 탭을 닫거나 브라우즈를 다시 시작하면 스풀은 삭제됩니다. **스풀 보관**을 켜면 `spool/kept/`로 옮겨 보관합니다.
  비정상 종료로 남은 실행 디렉터리는 24시간 뒤 다음 실행 때 정리됩니다.
- 검색은 백그라운드 스레드에서 메모리 구간과 스풀 파일을 순차 스캔하며 진행률을 표시합니다(ASCII 대소문자 무시, 한글은 그대로 일치).
- 상세 보기는 백그라운드에서 읽고 처음 256 KB만 표시합니다(**모두 보기**로 전체 표시, 복사는 항상 전체 복사).
- `SpoolEnabled: false`이면 예전처럼 메모리(`MaxRecords`)만 사용합니다.
- **목록 | 스트림** 전환(검색 줄): 스트림은 메시지 본문을 문서처럼 이어서 보여 줍니다. 메시지마다 헤더 줄(시간·종류·ID·대상·크기 및 복사 버튼)과
  본문 앞 20줄, “▼ N줄 더 보기”(펼치기/접기)가 있고 아래 상세 창은 숨겨집니다. 본문은 저장된 그대로 보이며
  (JSON 포맷이 꺼져 있었다면 한 줄), 긴 줄은 1,000자에서 잘라 가로 스크롤로 봅니다.
  메시지 높이는 스풀 인덱스의 줄 수로 계산하므로(인덱스는 그대로 메시지당 40 바이트) 화면에 보이는 메시지의 앞부분만 읽습니다.
  검색 하이라이트·이전/다음·일치 항목만·자동 스크롤이 그대로 동작하며, 목록/스트림 보기 선택은 다음 실행에도 유지됩니다.

> 스풀 파일은 메시지 본문을 **암호화 없이** 디스크에 기록합니다. 민감한 데이터를 다룬다면 `SpoolEnabled: false`로 끄거나
> 스풀 보관을 쓰지 마십시오.

- 단축키: Ctrl+T 새 탭, Ctrl+W 닫기, Ctrl+Tab 다음 탭, Ctrl+Shift+PgUp/PgDn 탭 이동, Ctrl+F 검색.
- 탭 순서 변경: 탭 이름 드래그, 오른쪽 클릭 메뉴의 왼쪽/오른쪽으로 이동, Ctrl+Shift+PgUp/PgDn.
- 탭 복제(오른쪽 클릭 메뉴): 같은 접속 정보·이름·입력값·제외/JSON 포맷 옵션으로 바로 옆에 새 탭을 엽니다. 로그는 비어 있으며, 수신·브라우즈는 시작하지 않습니다.
- 언어: **보기 > 언어**에서 시스템 / English / 한국어를 고르면 즉시 바뀌고 다음 실행에도 유지됩니다.
  우선순위: `--lang ko` > 저장된 선택 > 시스템 언어(`SOLACE_LANG`으로 덮어쓰기 가능). 이미 표시된 로그 문구는 바뀌지 않습니다.
  CLI 출력은 스크립트 호환을 위해 영어로 유지됩니다.
- 글꼴: **보기 > 글꼴…**에서 OS에 설치된 글꼴 목록으로 UI 글꼴(메뉴·버튼·레이블)과 메시지 글꼴(목록·상세·편집기)을
  각각 고르고 크기(8–32 pt)를 정합니다. 바꾸는 즉시 미리 보이며 **확인**을 누르면 유지되고, **취소**나 창 닫기를 누르면 원래대로 돌아가며, **기본값으로**를 누르면 내장 글꼴로 초기화됩니다.
  메시지 글꼴 목록은 고정폭 글꼴만 보이고 **모든 글꼴 표시**로 전체를 봅니다. 글꼴 선택은 `connectioninfo.json`이 아닌 사용자별 앱 상태에 저장되며,
  글꼴 파일 경로를 기억하므로 시작 시 글꼴 스캔이 없습니다. 선택한 글꼴에 없는 글자(예: 한글)는
  내장 글꼴 → 시스템 CJK 글꼴 순으로 대체되며, 읽을 수 없는 글꼴 파일은 알림 후 기본 글꼴을 씁니다.
- 언어 추가: `crates/solace-i18n/locales/<코드>.json`(en.json과 같은 키)을 만들고 `LANGUAGES`에 한 줄 추가합니다.
  `cargo test -p solace-i18n`이 누락 키, 자리표시자(`{name}`) 불일치, 코드에서 쓰는 미정의 키를 검사합니다.
- 로그: Windows `%LOCALAPPDATA%\solace-client\logs`, Linux `~/.local/share/solace-client/logs`, macOS `~/Library/Application Support/solace-client/logs` (`SOLACE_LOG=debug`로 상세화).

## CLI

접속 정보는 프로필(`-a`) 없이 직접 지정하거나, 프로필 설정을 덮어쓰도록 명령줄 옵션으로 전달할 수 있습니다.
`--host`가 있고 `connectioninfo.json`이 없으면 명령줄 값만으로 접속합니다(`--vpn` 기본 `default`).

| 옵션 | 환경 변수 | 덮어쓰는 항목 |
|---|---|---|
| `--host` | `SOLACE_HOST` | `HostName` |
| `--vpn` | `SOLACE_VPN` | `VPNName` |
| `-u, --user` | `SOLACE_USER` | `UserName` |
| `--password` / `--password-stdin` | `SOLACE_PASSWORD` | `Password` |
| `--semp-host` | `SOLACE_SEMP_HOST` | `SEMPHostName` |

> `--password` 값은 같은 머신의 다른 사용자에게 프로세스 목록으로 보일 수 있습니다. `SOLACE_PASSWORD`나
> `--password-stdin`을 쓰십시오.

```shell
# 설정 파일 없이
export SOLACE_PASSWORD=admin
solace-cli --host tcp://broker:55555 --vpn default -u admin receive -t 'orders/>'
echo "$PW" | solace-cli --host tcp://broker:55555 -u admin --password-stdin request -t svc/echo -m hi
# 프로필 + 일부만 덮어쓰기
solace-cli -a Local --host tcp://other:55555 browse -q DEV/QUEUE -n 10
```

```shell
# 원본 문법 그대로 (= send)
solace-cli -a Local -f examples/templates/sample.json APPLE BANANA

solace-cli send -a Local -f tpl.json A B --yes            # 확인 없이 전송
solace-cli send -a Local -f tpl.json A --listen-reply     # 응답 큐 대기
solace-cli send -a Local -f tpl.json A --topic a/b/c --direct --dry-run
solace-cli request -a Local --topic svc/echo -m '{"q":1}' --timeout 3000
# 본문의 변수는 send와 같이 치환됩니다 (셸이 먼저 치환하지 않도록 작은따옴표 사용)
solace-cli request -a Local --topic svc/echo -m '{"id":"${1}","time":"${TimeKey}","n":$[1,2,3]}' ORD-1
solace-cli browse -a Local -q DEV/QUEUE -n 100 --output jsonl > dump.jsonl
solace-cli browse -a Local --idle-timeout 5 --no-exclude --raw
solace-cli consume -a Local -q DEV/QUEUE -n 10 --yes      # 메시지 삭제됨

# 송신 대상 직접 지정: -q 큐 / -t 토픽, 응답 대상: --reply-queue 큐 / --reply-topic 토픽
solace-cli send -a Local -f tpl.json A -t orders/kr/new --reply-topic orders/reply/me
solace-cli send -a Local -f tpl.json A -q DEV/QUEUE --reply-queue REPLY/DEV/QUEUE

# 수신 대상 직접 지정: 큐(소비, 삭제) 또는 토픽 구독(여러 개, 와일드카드 * >)
solace-cli receive -a Local -t 'orders/>' -t 'alerts/*/high' -n 100 --output jsonl
solace-cli receive -a Local -q DEV/QUEUE --yes --idle-timeout 5
solace-cli queues -a Local --filter dev --json
solace-cli queues -a Local --filter 'DEV/*'            # * 임의의 문자열(0자 이상), ? 임의의 한 글자: 이름 전체와 비교(대소문자 무시)
solace-cli queues -a Local --filter dev --consumers   # + CONSUMERS / BROWSERS 열
#   CONSUMERS = 바인딩된 컨슈머 플로우(활성 + 대기), BROWSERS = 브라우저 플로우, ? = 조회 실패
#   SEMP v2 큐 객체에는 bind 수가 없어 큐마다 txFlows 를 1건씩 조회합니다(16개 병렬).
#   운영 브로커에서는 --filter 로 대상을 좁혀서 사용하십시오. GUI 큐 선택 창은 “컨슈머 수 조회” 버튼을
#   누를 때만, 필터에 보이는 큐만 조회합니다.
solace-cli profiles
```

전송 시 메시지마다 `[Enter] send, [k] skip, [a] send all, [q] quit` 선택을 묻는 프롬프트가 표시됩니다(`--yes`로 생략).
실패가 있으면 종료 코드 1.

| 명령 | 대상 지정 | 비고 |
|---|---|---|
| `send` | `-q/--queue` 또는 `-t/--topic`, 응답 `--reply-queue` 또는 `--reply-topic` | 기본: 프로필 `QueueName`; `--listen-reply` 는 프로필 `ReplyQueueName` |
| `request` | `-q/--queue` 또는 `-t/--topic` | 응답은 API의 P2P inbox로 수신 |
| `receive` | `-q/--queue`(소비, `--yes` 필요) 또는 `-t/--topic` 반복 | 토픽은 direct 구독, 와일드카드 `*`(한 레벨/접두어), `>`(나머지 레벨) |
| `browse` / `consume` | `-q/--queue` | 토픽은 브라우징할 수 없으므로 `receive --topic` 사용 |

## 테스트

```shell
cargo test --workspace
cargo clippy --workspace --all-targets
```

### 실제 브로커 연동 테스트

Podman(또는 Docker)으로 PubSub+ Standard를 띄웁니다. 10.x 브로커는 `nofile` hard limit 524288 이상을 요구합니다.
이미지가 uid 1000001로 동작하므로 rootless podman에서 subuid 범위 밖이면 `sudo podman`을 사용합니다.

```shell
sudo podman run -d --name solace   -p 127.0.0.1:55555:55555 -p 127.0.0.1:8080:8080   --shm-size=1g --ulimit core=-1 --ulimit nofile=2448:1048576   --env username_admin_globalaccesslevel=admin --env username_admin_password=admin   docker.io/solace/solace-pubsub-standard:latest

# 테스트 큐 생성 (SEMP v2)
curl -u admin:admin -H "Content-Type: application/json" -X POST   http://127.0.0.1:8080/SEMP/v2/config/msgVpns/default/queues   -d '{"queueName":"IT/QUEUE","accessType":"exclusive","permission":"consume","ingressEnabled":true,"egressEnabled":true}'

SOLACE_IT_HOST=tcp://127.0.0.1:55555 SOLCLIENT_LIB=/path/to/libsolclient.dll   cargo test -p solace-engine --test broker -- --test-threads=1
```

`SOLACE_IT_HOST`가 없으면 연동 테스트는 건너뜁니다.
Listen reply 확인용 큐 응답기: `cargo run -p solclient --example responder -- <lib> <host> <vpn> <user> <password> <queue> [count]`.

Request/reply 확인용 토픽 응답기(C, Solace C API 사용): `tools/c-replier/replier.c`.

```shell
gcc -O2 -o replier replier.c -I<solclient>/include -L<solclient>/lib -lsolclient -Wl,-rpath,<solclient>/lib
./replier tcp://127.0.0.1:55555 default admin admin "it/request/>"        # 즉시 응답
./replier tcp://127.0.0.1:55555 default admin admin "it/slow/>" 3000      # 3초 지연 응답
SOLACE_IT_REQUEST_TOPIC=it/request/session cargo test -p solace-engine --test broker -- --test-threads=1
```

검증 이력 (2026-11-28, 브로커 10.26.0 arm64 / Podman, 클라이언트 Windows x64 + solClient C API 10.0.0):
SEMP 큐 목록, SDT stream·Binary 전송, 한글 디코딩, Browse(비파괴, Exclude), Consume(처리한 메시지만 ack),
Listen reply(`JMSCorrelationID` selector, 응답 ack), 응답 없음 타임아웃, 없는 큐 bind 실패, GUI Browse 탭.
Browse 스풀(실제 브로커): 300 × 16 KB, Format on/off 플래그, 파일 재읽기 일치, 세그먼트 삭제(상한 512 KB), 종료 후 정리.
Linux aarch64(Ubuntu 20.04, oci-vm1)에서 네이티브 빌드·clippy·단위 테스트·브로커 연동 테스트·CLI·GUI(Xvfb) 확인.
토픽 Request/reply: SDT stream·Binary·한글·파일·stdin 입력, 3초 지연 응답 수신, `--timeout` 초과·구독자 없음 시 타임아웃 오류,
세션 액터 경유 50회 연속 요청 p50 206 ms / p95 444 ms (클라이언트-브로커 RTT 약 209 ms, 즉 요청당 약 1 RTT).

### 설명서 스크린샷

설명서 스크린샷 다시 만들기: GUI의 `SOLACE_GUI_SCREENSHOT` / `SOLACE_GUI_DEBUG_OPEN` (`apps/solace-gui/src/app.rs` `debug_open` 참고).

## 현재 한계

- Listen reply는 전송마다 응답 큐에 selector flow를 bind/unbind하므로 원거리 브로커에서 전송당 여러 번의 RTT가 걸립니다(RTT 209 ms에서 약 1.9 s).
- macOS는 CI 설정만 있고 직접 빌드·실행 검증은 하지 않았습니다.
- TLS 인증서 설정, Kerberos 등 고급 세션 속성은 아직 노출하지 않았습니다.

## 라이선스

MIT — [LICENSE](LICENSE). 앱 아이콘은 원본 프로젝트의 것(MIT, `assets/LICENSE-icon.txt`).
Solace C API(`libsolclient`)는 포함하지 않으며 Solace의 라이선스로 배포됩니다.
