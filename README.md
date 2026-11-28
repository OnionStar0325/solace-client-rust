# Solace Client (Rust)

[OnionStar0325/SolaceClient](https://github.com/OnionStar0325/SolaceClient)(.NET 6 WinForms)를 Rust로 다시 만든
**멀티 OS 데스크톱 + CLI** Solace PubSub+ 클라이언트입니다.

| 항목 | .NET 원본 | 이 프로젝트 |
|---|---|---|
| OS | Windows | Windows / macOS / Linux |
| UI | 단일 폼 + 브라우저 팝업 창 | **접속 세션 = 탭**, 탭마다 *Send / Receive* 와 *Browse* 모드 |
| CLI | `-a -f` 템플릿 전송 | `send` / `request` / `browse` / `consume` / `queues` / `profiles` (기존 `-a -f` 문법 호환) |
| 설정 | `connectioninfo.json`, `aliases.yaml` | 같은 파일 그대로 사용 (+ 선택 키) |

## 구조

```
crates/
  solace-core     설정·템플릿·별칭·히스토리·JSON 포맷·필터 (순수 로직, OS/네트워크 무관)
  solclient       Solace C API(libsolclient) 최소 FFI. 런타임 동적 로딩 → 빌드에 SDK 불필요
  solace-semp     SEMP v2 모니터 API (큐 목록, 페이지네이션 지원)
  solace-engine   세션 액터, 메시지 파이프라인, 백엔드(solclient / mock)
apps/
  solace-cli      CLI  (bin: solace-cli)
  solace-gui      데스크톱 GUI (bin: solace-client)
    theme.rs / widgets.rs   디자인 토큰 + 공용 위젯 (모든 화면이 공유 → UI 통일)
    message_log.rs          두 모드가 같이 쓰는 메시지 로그 컴포넌트
    tab/                    세션 탭, exchange(송/수신) 뷰, browse 뷰
    dialogs/                새 세션, 큐 선택(SEMP)
examples/                   connectioninfo.json, aliases.yaml, 템플릿 예시
```

자세한 설계와 성능 개선 내역: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)

## 빌드

Rust 1.82 이상.

```shell
cargo build --release
# target/release/solace-client(.exe)  GUI
# target/release/solace-cli(.exe)     CLI
```

Linux 는 GUI 빌드에 `libxkbcommon-dev libxcb-*-dev libwayland-dev libgl1-mesa-dev` 가 필요합니다.

### Solace C 라이브러리

빌드에는 필요 없고, **실제 브로커에 접속할 때만** 필요합니다.
[Solace C API](https://solace.com/downloads/) 의 공유 라이브러리를 아래 중 한 곳에 둡니다.

| OS | 파일 |
|---|---|
| Windows | `libsolclient.dll` (+ 같은 폴더의 `libcrypto*.dll`, `libssl*.dll`) |
| macOS | `libsolclient.dylib` |
| Linux | `libsolclient.so` |

검색 순서: `--lib` / `SOLCLIENT_LIB` → `connectioninfo.json` 의 `SolclientLibrary` → 실행 파일 폴더 → 작업 폴더 → OS 기본 경로(PATH, `LD_LIBRARY_PATH`, `DYLD_LIBRARY_PATH`).

브로커 없이 써 보려면 `--mock` (프로세스 내 가짜 브로커: `DEV/QUEUE`, `REPLY/DEV/QUEUE`, 1초마다 메시지가 쌓이는 `DEMO/TICKER`).

## 설정

`connectioninfo.json` 검색 순서: `--config` / `SOLACE_CONFIG` → 작업 폴더 → 실행 파일 폴더 → 사용자 설정 폴더
(Windows `%APPDATA%\solace-client`, macOS `~/Library/Application Support/solace-client`, Linux `~/.config/solace-client`).
`aliases.yaml` 도 같은 순서로 찾습니다.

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
  "SolclientLibrary": "C:/solclient/bin/Win64/libsolclient.dll"
}
```

- 원본의 단일 접속 형식(`{ "HostName": ... }`)도 읽습니다.
- `MaxRecords` 이하 키는 새로 추가된 선택 항목입니다.
- 메시지 변수: `${1}`, `${2}`… (CLI 인자), `${TimeKey}` (`yyyyMMddHHmmssfffffff`), `$[1,2,3]` (무작위 선택).

## GUI

```shell
solace-client                       # 시작 화면에서 프로필 선택
solace-client --open Local --open Staging      # 탭 2개로 바로 시작
solace-client --open Local --mode browse       # Browse 모드로 열고 큐 브라우징 자동 시작
solace-client --mock                # 브로커 없이 체험
```

- **탭 = 접속 세션.** 탭마다 독립된 세션/스레드/solClient 컨텍스트를 가집니다.
- **Send / Receive 모드**: Queue/Topic, Publish/Request, Persistent, 인코딩(SDT stream = 원본 호환 / Binary),
  Listen reply(응답 큐), 큐 Consume, 편집기(Format JSON, Remove escapes, 별칭 확장, 히스토리 Alt+↑/↓, Ctrl+Enter 전송).
- **Browse 모드**: 비파괴 브라우징, Pause/Resume, Exclude 패턴 on/off, JSON 포맷, 수신/제외 카운터.
- 두 모드는 같은 메시지 로그(검색·이전/다음 매치·매치만 보기·상세 보기·복사·"Use as message")를 사용합니다.
- 모드를 바꿔도 다른 모드는 백그라운드에서 계속 동작하며, 탭 헤더에 안 읽은 건수가 표시됩니다.
- 단축키: Ctrl+T 새 탭, Ctrl+W 닫기, Ctrl+Tab 다음 탭, Ctrl+F 검색.
- 로그: Windows `%LOCALAPPDATA%\solace-client\logs`, Linux `~/.local/share/solace-client/logs`, macOS `~/Library/Application Support/solace-client/logs` (`SOLACE_LOG=debug` 로 상세화).

## CLI

```shell
# 원본 문법 그대로 (= send)
solace-cli -a Local -f examples/templates/sample.json APPLE BANANA

solace-cli send -a Local -f tpl.json A B --yes            # 확인 없이 전송
solace-cli send -a Local -f tpl.json A --listen-reply     # 응답 큐 대기
solace-cli send -a Local -f tpl.json A --topic a/b/c --direct --dry-run
solace-cli request -a Local --topic svc/echo -m '{"q":1}' --timeout 3000
solace-cli browse -a Local -q DEV/QUEUE -n 100 --output jsonl > dump.jsonl
solace-cli browse -a Local --idle-timeout 5 --no-exclude --raw
solace-cli consume -a Local -q DEV/QUEUE -n 10 --yes      # 메시지 삭제됨
solace-cli queues -a Local --filter dev --json
solace-cli profiles
```

전송 시 메시지마다 `[Enter] send, [k] skip, [a] send all, [q] quit` 를 묻습니다(`--yes` 로 생략).
실패가 있으면 종료 코드 1.

## 테스트

```shell
cargo test --workspace
cargo clippy --workspace --all-targets
```

### 실제 브로커 연동 테스트

Podman(또는 Docker)으로 PubSub+ Standard 를 띄웁니다. 10.x 브로커는 `nofile` hard limit 524288 이상을 요구합니다.
이미지가 uid 1000001 로 동작하므로 rootless podman 에서 subuid 범위 밖이면 `sudo podman` 을 사용합니다.

```shell
sudo podman run -d --name solace   -p 127.0.0.1:55555:55555 -p 127.0.0.1:8080:8080   --shm-size=1g --ulimit core=-1 --ulimit nofile=2448:1048576   --env username_admin_globalaccesslevel=admin --env username_admin_password=admin   docker.io/solace/solace-pubsub-standard:latest

# 테스트 큐 생성 (SEMP v2)
curl -u admin:admin -H "Content-Type: application/json" -X POST   http://127.0.0.1:8080/SEMP/v2/config/msgVpns/default/queues   -d '{"queueName":"IT/QUEUE","accessType":"exclusive","permission":"consume","ingressEnabled":true,"egressEnabled":true}'

SOLACE_IT_HOST=tcp://127.0.0.1:55555 SOLCLIENT_LIB=/path/to/libsolclient.dll   cargo test -p solace-engine --test broker -- --test-threads=1
```

`SOLACE_IT_HOST` 가 없으면 연동 테스트는 건너뜁니다.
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
토픽 Request/reply: SDT stream·Binary·한글·파일·stdin 입력, 3초 지연 응답 수신, `--timeout` 초과·구독자 없음 시 타임아웃 오류,
세션 액터 경유 50회 연속 요청 p50 206 ms / p95 444 ms (클라이언트-브로커 RTT 약 209 ms, 즉 요청당 약 1 RTT).

## 현재 한계

- Listen reply 는 전송마다 응답 큐에 selector flow 를 bind/unbind 하므로 원거리 브로커에서 전송당 수 RTT 가 걸립니다(RTT 209 ms 에서 약 1.9 s).
- macOS·Linux 빌드는 CI 설정만 있고 직접 실행 검증은 하지 않았습니다.
- TLS 인증서 설정, Kerberos 등 고급 세션 속성은 아직 노출하지 않았습니다.
