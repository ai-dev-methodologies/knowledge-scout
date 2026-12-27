# 원격 MCP (v0.2.0)

[README](../../README.ko.md) | [English](../REMOTE-MCP.md)

**상태: v0.2.0에 구현됐습니다.** 아래 명령과 옵션은 `ks key --help`, `ks mcp serve --help`와 일치합니다. `--http` 없이는 MCP 서버가 내 컴퓨터에서 stdio로만 동작합니다([설치](INSTALL.md) 참고). 공개 샘플을 담은 서버를 Docker로 띄워 보려면 [SHOWCASE](../SHOWCASE.md)(영문)를 보세요.

## 무엇인가

같은 `ks` 엔진에 작은 HTTP 모드를 더한 것입니다. 카드가 있는 컴퓨터에 접속하지 않은 사람도, 운영자가 발급한 키로 자기 Claude Code에서 그 카드를 검색할 수 있습니다.

- **검색만 합니다.** 원격 서버는 `ks_search`와 `ks_get` 두 도구만 등록합니다. 웹 검색, 기록, 수집, 카드 만들기, 색인 재생성은 서버의 운영자만 합니다. `ks_search_web`과 `ks_record`는 클라이언트가 직접 호출해도 HTTP로는 쓸 수 없습니다.
- **계정이 아니라 키입니다.** 운영자가 API 키를 발급합니다. 서버는 키의 SHA-256 해시와 역할, 목적, 사용자 표시만 그 인스턴스의 Redis에 저장합니다. 키 원문은 본인만 읽을 수 있는 파일에 한 번만 나옵니다.
- **역할이 보이는 범위를 정합니다.**

  | 역할 | `ks_search`와 `ks_get` |
  | --- | --- |
  | `reader` | `scope: public`인 카드만. `ks_get`은 정해진 필드만 돌려줍니다: `id`, `title`, `summary`, `problems`, `limits`, `evidence_type`, `entities`, `techniques`, `domains`, `topic`, `published_at`. 출처 URL, 출처 경로, 카드 키는 없습니다. `ks_search`는 카드만으로 순위를 매깁니다. 긴 요약에만 있는 내용으로는 카드를 찾지도, 순서를 바꾸지도 않습니다. |
  | `admin`, `owner` | 출처 필드를 포함한 카드 Markdown 전체와, 있으면 그 글의 긴 요약. 긴 요약의 대목으로 찾은 `ks_search` 결과에는 그 대목(`passage`)이 붙습니다. `meaning_search`에는 질문을 의미로도 찾았는지, 아니라면 그 이유가 나옵니다. |

- **기본은 닫혀 있습니다.** loopback이 아닌 주소에서는 유효한 키가 하나도 없으면 서버가 시작하지 않고, 그런 주소에서 `--no-auth`도 거부합니다. 키 저장소에 닿지 못하면 요청을 거부하고(HTTP 503) 도구를 실행하지 않습니다. 요청마다 Host와 Origin을 검사합니다.

## 운영자: 키를 발급하고 서버를 띄운다

```bash
# 키 발급. 키 원문은 파일에만 쓰고(권한 0600, 이미 있으면 거부), 화면에는 id만 나옵니다
ks key issue --role reader --purpose <목적> --user <사용자 표시> --out <파일>
ks key list              # id, 역할, 목적. 키와 해시는 보여 주지 않습니다
ks key revoke <id>       # 다음 요청부터 바로 적용됩니다

ks mcp serve --data <data> --http 127.0.0.1:8790 --min-role reader
```

- `--min-role reader|admin|owner`는 서버가 받는 가장 낮은 역할입니다. `scope`가 `public`이 아닌 카드가 하나라도 있는 풀은 `--min-role reader`로 시작하지 않습니다.
- `--no-auth`는 loopback 주소에서만 쓸 수 있고, 모든 호출자에게 `reader` 역할을 줍니다.
- Host 검사: loopback 이름(`localhost`, `127.0.0.1`, `::1`)은 항상 허용하므로 SSH 터널은 추가 설정 없이 됩니다. 다른 이름으로 열려면 `--allowed-host <이름>[,<이름>...]`으로 적습니다(반복 가능, 포트는 붙이지 않습니다). 빈 값은 무시합니다.
- `Origin` 헤더가 있는 요청은 `--allowed-origin`에 적지 않으면 거부합니다. 명령줄 클라이언트는 이 헤더를 보내지 않습니다.
- `--keep-warm <분>`(기본은 꺼짐, 1 이상)은 호스트가 쉬는 메모리를 거두어 가서 한동안 쉰 뒤 첫 검색이 느려지는 가상 서버에 씁니다([이유](HOW-IT-WORKS.md#어디에서-도는가-2026-12-23-결정)). 시작할 때 한 번, 그 뒤로는 한 차례가 끝나고 그만큼 지날 때마다 서버가 검색이 쓰는 것을 읽습니다. 임베딩을 한 번 호출하고(`KS_EMBED_URL`이 있을 때), 검색 때마다 하듯 `cards/`와 `long/`의 파일을 검사하고, 용어 사전(`terms`)을 훑고, Redis 색인을 읽습니다. 색인에서는 카드, 카드 단어 색인(`pairs`: 카드에 나오는 이웃한 두 글자마다 짧은 질의 하나), 대목의 단어·표·벡터를 읽습니다. `ks` 프로세스가 자기 메모리에 둔 대목 표와 긴 요약의 본문은 읽지 않습니다. 별도 연결을 쓰고 읽기만 합니다. 차례마다 로그 한 줄을 남깁니다: `ks mcp keep-warm embedding=ok files=<n> terms=<n> cards=<n> pairs=<n> words=<n> passages=<n> vectors=<n> ms=<n>`. 실패한 부분은 그 줄에 적고(`embedding=failed (...)`, `files=failed (...)`, `redis=failed (...)`) 서버는 계속 돕니다.
- `--topic-policy <파일>`(기본은 꺼짐)은 주제마다 카드가 며칠 동안 최신인지를 적은 파일입니다([형식](../../ARCHITECTURE.md#3-search-flow-the-method-chosen-by-evaluation-2026-11-10)). 파일을 읽지 못하면 서버가 시작하지 않고, 시작할 때 한 번만 읽습니다. 이 옵션을 주면 역할에 관계없이 모든 `ks_search` 결과에 아래 필드가 붙습니다. 결과의 순서는 옵션이 없을 때와 같습니다.

  | 필드 | 뜻 |
  | --- | --- |
  | `candidates[].topic`, `candidates[].published_at` | 카드의 주제와 발행일(카드에 없으면 `null`) |
  | `candidates[].period.status` | `within`, `beyond`(그 주제의 최신 기간보다 오래됨), `unknown`(읽을 수 있는 발행일이 없음) |
  | `candidates[].period.age_days`, `.current_days` | 발행된 지 며칠이 지났는지(모르면 `null`)와 그 주제의 카드를 최신으로 보는 일수 |
  | `period_policy` | 정책의 `version`과 지난 일수를 센 기준일 `as_of`(UTC) |

- 요청마다 stderr에 한 줄을 남깁니다: 키 id, 역할, 도구, 지연, 결과 코드. 키 자체는 남기지 않습니다.

## 사용자: 키로 연결한다

운영자가 준 주소와 키만 있으면 됩니다. 내 컴퓨터에는 Redis도 `ks`도 임베딩 모델도 카드도 필요 없습니다. 질문의 임베딩은 서버가 합니다.

운영자의 호스트로 터널을 열고, Claude Code가 로컬 쪽 끝을 보게 합니다. 자리표시자를 바꿔 쓰세요.

```bash
ssh -L 8790:127.0.0.1:8790 <ssh-host>
```

```json
{
  "mcpServers": {
    "ks-remote": {
      "type": "http",
      "url": "http://127.0.0.1:8790/mcp",
      "headers": { "Authorization": "Bearer ${KS_KEY}" }
    }
  }
}
```

키는 `KS_KEY` 환경 변수에 넣습니다(운영자가 준 키 파일에서 읽으세요. 명령줄에 붙여 넣으면 셸 기록에 남습니다). 쓰는 Claude Code 버전이 `headers` 안의 `${VAR}`를 풀어 주는지 확인하세요. 설정에서 `allowedMcpServers`로 MCP 서버를 제한했다면 이 서버도 허용해야 합니다. 허용하지 않으면 Claude Code가 이 서버를 막아 연결되지 않고 도구도 보이지 않습니다(`claude -p`에서는 stderr에 `Warning: MCP server blocked by enterprise policy: <이름>`이 나옵니다).

Claude Code 플러그인의 `/ks:search`도 이 서버로 쓸 수 있습니다. 플러그인을 설치하고 설정값은 비워 두세요. 그러면 플러그인의 로컬 서버는 시작하지 않고 스킬은 원격 서버를 씁니다. 카드를 적용한 결과를 기록하는 기능(`ks_record`)은 쓸 수 없습니다.

응답: 키가 없거나 틀리거나 폐기됐으면 401, `--min-role`보다 낮은 역할이거나 허용되지 않은 Host면 403입니다.

## 다루지 않는 것

TLS와 공개 인터넷 엔드포인트는 v0.2.0 범위가 아닙니다. 기본 경로는 위의 SSH 터널입니다. 서버를 직접 노출할지는 운영자가 따로 정할 일입니다.
