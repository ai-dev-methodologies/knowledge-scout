# 설치와 설정

[README](../../README.ko.md) | [English](../INSTALL.md) | 한국어

지원 플랫폼: macOS에서 개발하고 실제로 써 봤습니다. Linux는 CI(ubuntu)에서 전체 테스트가 통과하고 검색 서버(`ks mcp serve`)를 실제로 돌리고 있습니다. 브라우저 수집은 Linux에서 확인하지 않았습니다. Windows는 지원하지 않습니다.

이 문서는 카드를 가진 운영자용입니다. 다른 사람의 카드를 검색할 주소와 키를 받았다면 여기 있는 설치는 필요 없습니다. [원격 MCP](REMOTE-MCP.md#사용자-키로-연결한다)를 보세요.

## 바로 써 보기

[Docker](https://docs.docker.com/get-docker/)(Compose 포함)가 실행 중이고 [Rust](https://rustup.rs)가 설치돼 있으면 됩니다.

```bash
git clone https://github.com/ai-dev-methodologies/knowledge-scout
cd knowledge-scout
bash scripts/quickstart.sh
```

스크립트는 저장소 안에서 `ks`를 빌드하고 새 비밀번호로 전용 Redis를 띄웁니다. 이어서 공개 샘플 카드를 색인합니다. 샘플은 한국어로 쓴 카드입니다. 질문 하나에 카드 세 장을 보여 주고 `ks eval`로 샘플 질문을 채점합니다. `.env`와 1단계의 `ks-redis` 컨테이너, 설치해 둔 `ks`는 건드리지 않습니다. 다시 실행해도 됩니다.

전용 컨테이너 이름은 `ks-quickstart-redis`입니다. 127.0.0.1의 6399~6418 가운데 한 포트를 쓰고, 멈추기 전까지 계속 돕니다. 이 스크립트로는 처음 띄운 클론에서만 다시 실행하거나 멈출 수 있습니다.

```bash
bash scripts/quickstart.sh --down   # 그 컨테이너만 멈춥니다. 지우는 것은 없습니다
docker rm ks-quickstart-redis       # 선택: 멈춘 컨테이너를 삭제합니다
```

비밀번호와 Redis URL은 `.ks-data/quickstart/redis.env`(권한 0600)에 있습니다. 이 파일은 git에 올라가지 않습니다.

아래 단계는 내 카드 모음을 꾸리는 순서입니다. 위의 시험 실행과는 따로 갑니다. 클론한 저장소의 루트에서 실행하세요. Compose를 포함한 Docker와 Rust가 필요합니다. 4단계에는 Claude Code가 있어야 하고, 셸에서 설정하려면 `jq`도 필요합니다.

## 1. Redis

검색 색인은 Redis에 둡니다. 저장소 루트에 `.env` 파일을 만들어 `KS_REDIS_PASSWORD=<비밀번호>`를 적고(포트를 바꾸려면 `KS_REDIS_PORT`도 적습니다. 기본값은 6379), Redis를 띄웁니다. `.env`는 git에 올라가지 않으며, 비밀번호를 저장소에 넣지 않습니다. 아래 첫 줄은 무작위 비밀번호로 `.env`를 만듭니다. 이미 있는 `.env`는 그대로 둡니다.

```bash
[ -e .env ] || ( umask 077; printf 'KS_REDIS_PASSWORD=%s\n' "$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')" > .env )
docker compose up -d --wait   # Redis가 준비되면 돌아옵니다
```

포트를 바꿨다면 아래에 나오는 `6379`를 그 번호로 읽으세요.

## 2. `ks` 설치

플러그인은 `ks` 실행 파일을 포함하지 않으므로 먼저 설치해야 합니다.

```bash
cargo install --locked --git https://github.com/ai-dev-methodologies/knowledge-scout --tag v0.4.0 ks-cli
# 또는 클론한 저장소에서(main은 긴 요약도 검색하고 영어 카드도 받습니다. 0.4.0에는 없습니다)
cargo install --locked --path crates/ks-cli
```

설치되는 실행 파일은 `ks`입니다. 경로는 `command -v ks`로 확인합니다(보통 `~/.cargo/bin/ks`). 아무것도 나오지 않으면 `PATH`에 `~/.cargo/bin`을 넣으세요. 이 경로는 플러그인을 설치할 때 입력합니다.

## 3. 카드 데이터 디렉터리와 색인

카드와 어휘 사전은 이 저장소 밖의 비공개 디렉터리(`<data>`)에 둡니다.

```
<data>/
├── cards/<topic>/<id>.md    # 카드 1장 = 파일 1개
└── vocab/terms.yaml         # 어휘 사전 (terms.yml, terms.json도 가능)
```

`examples/sample-data`가 이 구조이므로 두 파일의 형식을 여기서 볼 수 있습니다. 내 카드는 `/ks:add`(4단계)로 만듭니다. 카드는 검색할 때 쓰는 언어에 맞춰 한국어나 영어로 씁니다. 릴리스 0.4.0은 한국어 카드만 받으므로, 영어 카드에는 `main`에서 빌드한 `ks`가 필요합니다(2단계). 한국어 카드는 `problems`의 항목마다 한글이 있어야 하고 40자까지입니다. 영어 카드는 항목마다 라틴 문자가 있어야 하고 80자까지이며, `problems`와 요약과 한계에 한글이 없어야 합니다. 그렇지 않으면 `ks card validate`가 카드를 거부합니다. 샘플 카드는 한국어입니다.

색인을 다시 만들면 그 Redis에 있던 색인이 바뀝니다. 다른 색인이 없는 Redis를 쓰세요.

```bash
ks card validate --data <data>      # 카드 형식 검증
( set -a; . ./.env; set +a; ks index rebuild --data <data> )   # Redis 색인 재생성
```

`.env`는 서브셸 안에서만 불러옵니다. 비밀번호가 대화형 셸의 환경변수에 남지 않게 하기 위해서입니다.

`KS_REDIS_URL`(예: `redis://:<비밀번호>@127.0.0.1:6379`)을 직접 설정해도 됩니다. 카드나 어휘 사전이 바뀌면 색인을 다시 만들어야 하며, 그전에는 검색이 오류로 멈추고 재생성 명령을 안내합니다.

### 긴 요약과 의미 검색 (선택)

이 설정이 없으면 카드와 단어로만 검색합니다.

긴 요약은 카드마다 하나씩 더 두는 파일입니다. 위치는 `<data>/long/<id 앞 2자>/<id>.md`입니다. 앞머리(`schema: long-v1`, `id`, `source_sha256`)를 적고 그 아래에 Markdown 본문을 씁니다. `source_sha256`은 카드의 `sha256`과 같아야 합니다. `ks`는 이 파일을 만들지 않으니 각자 쓰는 도구로 만드세요([ARCHITECTURE 데이터 구조](../../ARCHITECTURE.md#2-data-one-card--one-md-file), 영문). `long/` 디렉터리가 있으면 색인을 만들 때 요약을 대목으로 나눠 넣고, 검색은 대목을 단어로 찾습니다. `main`에서 빌드해야 되고 0.4.0에는 없습니다.

대목을 뜻으로도 찾으려면 내 컴퓨터에 bge-m3 임베딩 서버를 띄우고 그 주소를 `KS_EMBED_URL`에 적습니다. 형식은 `http://127.0.0.1:<포트>` 또는 `unix:<소켓 절대 경로>`이고 다른 주소는 거부합니다. llama.cpp를 쓰면 이렇게 띄웁니다.

```bash
llama-server -m <bge-m3 .gguf 파일> --embeddings -ub 2048 --host 127.0.0.1 --port 8080
```

`-ub`는 빼지 마세요. llama-server의 기본값은 512토큰이라 그보다 긴 대목은 벡터가 만들어지지 않습니다. 이어서 다른 터미널에서 색인을 만듭니다.

```bash
( set -a; . ./.env; set +a; KS_EMBED_URL=http://127.0.0.1:8080 ks index rebuild --data <data> )
```

결과의 `passages`와 `with_vector`가 대목 수와 벡터가 있는 대목 수입니다. 벡터가 있는 비율이 80% 미만이면 의미 검색은 꺼진 채로 있습니다. 벡터는 `<data>/.cache/`에 저장되니 이 디렉터리는 버전 관리에서 빼세요.

검색할 때도 질문을 임베딩해야 하므로 `KS_EMBED_URL`이 필요합니다. 플러그인이 서버에 넘기는 값은 `KS_REDIS_URL`뿐입니다. 그래서 `KS_EMBED_URL`은 Claude Code를 실행하는 셸 환경에 설정합니다. 플러그인에서 이 방법이 통하는지는 확인하지 않았습니다. 검색 결과의 `meaning_search`를 보면 뜻으로 찾았는지 알 수 있습니다. `no-server`면 환경변수가 서버까지 가지 않은 것입니다. 자세한 내용은 [ARCHITECTURE 검색 흐름](../../ARCHITECTURE.md#3-search-flow-the-method-chosen-by-evaluation-2026-11-10)(영문)에 있습니다.

## 4. Claude Code 플러그인 설치

```
/plugin marketplace add ai-dev-methodologies/knowledge-scout
/plugin install ks@knowledge-scout
```

셸에서 한 줄로 설치하려면 다음을 실행합니다.

```bash
claude plugin install ks --marketplace ai-dev-methodologies/knowledge-scout
```

설치한 뒤 아래 세 값을 설정해야 MCP 서버가 실행됩니다. 셸에서 `claude plugin install`로 설치하면 값을 묻지 않고 "3 userConfig options not yet set" 안내로 끝나니 이어서 설정합니다. Claude Code 안에서는 `/plugin configure ks@knowledge-scout`를 실행합니다. 셸에서는 JSON을 표준 입력으로 넘깁니다(`jq` 필요).

```bash
read -rs KS_REDIS_URL && export KS_REDIS_URL   # Redis URL을 화면과 셸 기록에 남기지 않고 입력
jq -cn --arg ks "$(command -v ks)" --arg data "<data>" \
  '{ks_path: $ks, data_dir: $data, redis_url: env.KS_REDIS_URL}' \
  | claude plugin configure ks@knowledge-scout --values-stdin
```

Redis URL을 `--config` 같은 명령 인자로 넘기면 비밀번호가 셸 기록과 프로세스 목록에 남으니 쓰지 않습니다.

| 값 | 내용 |
| --- | --- |
| `ks` 실행 파일 | 2단계에서 확인한 경로 |
| 카드 데이터 디렉터리 | 3단계의 `<data>` |
| Redis URL | `redis://:<비밀번호>@127.0.0.1:6379` 형식. 비밀번호에 `@`, `:`, `/`, `%` 같은 문자가 있으면 퍼센트 인코딩합니다 |

Redis URL은 비밀번호를 포함하므로 OS 자격 증명 저장소에 저장됩니다. 나머지 두 값은 Claude Code 설정에 저장됩니다.

[바로 써 보기](#바로-써-보기)를 마쳤다면 세 값은 스크립트가 이미 만들어 두었습니다. 저장소 루트에서 아래를 실행하면 샘플 카드로 플러그인을 써 볼 수 있습니다. 설정해 둔 값은 덮어씁니다. 플러그인이 이미 내 카드를 가리킨다면 건너뛰세요.

```bash
( set -a; . ./.ks-data/quickstart/redis.env; set +a
  jq -cn --arg ks "$PWD/target/release/ks" --arg data "$PWD/examples/sample-data" \
    '{ks_path: $ks, data_dir: $data, redis_url: env.KS_REDIS_URL}' \
    | claude plugin configure ks@knowledge-scout --values-stdin )
```

연결 확인: Claude Code의 `/mcp` 목록에서 `plugin:ks:ks`가 연결됐는지 봅니다. 설정의 `allowedMcpServers`로 MCP 서버를 제한하고 있다면 ks 서버도 허용해야 합니다. 허용하지 않으면 Claude Code가 이 서버를 막아 연결되지 않고 도구도 보이지 않습니다(`claude -p`에서는 stderr에 `Warning: MCP server blocked by enterprise policy: <이름>`이 나옵니다).

## 스킬

- `/ks:search <업무 설명>`: 카드에서 후보를 찾아 A/B/C로 판정합니다.
- `/ks:research <주제>`: Google 웹 조사로 자료 후보를 모읍니다. 직접 호출할 때만 실행됩니다.
- `/ks:add <URL, 파일 경로, 또는 글>`: 글 한 편을 카드 1장으로 만듭니다. 카드 키와 id는 `ks card id`로 정하고, 초안을 보여 주고 동의를 받은 뒤 저장하고 `ks card validate`로 검증합니다. 신뢰할 수 없는 출처를 처리하므로 이 스킬은 어떤 도구도 미리 허용하지 않습니다(실제로 확인 창이 뜨는지는 Claude Code 권한 설정에 따릅니다). 색인 재생성은 Redis 비밀번호가 필요하므로 3단계의 명령을 직접 실행합니다.

## 발견 단계 (선택)

수집할 글을 `ks discover`로 고르려면 터미널에서 `ks discover init --dir <디렉터리>`를 실행하고 질문에 답합니다. 내 카드 모음의 시점·수집량 정책을 정하는 질문이며, 제안하는 값은 모두 바꿀 수 있는 출발점입니다. 답은 `<디렉터리>`의 `discovery.yaml`, `topics.yaml`, `topic-policy.json`에 적고, 이미 있는 파일은 덮어쓰지 않습니다. `discovery.yaml`이 있으면 거기 적힌 채택 기준을 따르고, 나머지 둘 중 하나라도 이미 있는 디렉터리에서는 실행을 거부합니다. 질문은 v0.4.0보다 새 빌드에 있습니다. 각 선택의 뜻은 [수집·최신 기준 정책](collection-policy.md)에 있습니다.

`--no-ask`를 주면 묻지 않고 템플릿을 씁니다. 스크립트에는 이 옵션을 넣으세요. 터미널에서 직접 실행한 스크립트 안에서도 `init`은 질문하기 때문입니다. CI 작업(`CI`가 설정된 환경)에서는 묻지 않습니다. 스크립트에 내 정책을 주려면 `--answers <파일>`로 같은 답을 YAML에서 읽습니다. 꼭 적어야 하는 것은 `id`와 `title`뿐이고, 생략한 값은 Enter를 눌렀을 때의 값이 됩니다.

```yaml
topics:
  - {id: warehouse-logistics, title: Warehouse logistics, pace: durable, history: new}   # pace: fast | between | durable
    # history: new | continuous. 숫자를 직접 정할 때: current_days, window_days, half_life_days
threshold: 0.55
expand_max_per_topic: 0
```

## Google 로그인

웹 조사(`/ks:research`)에는 로그인된 Google 프로필이 필요합니다. 터미널에서 사람이 직접 `ks auth google`을 실행해 로그인합니다. 표준 입력이 터미널이 아니면 거부하므로 에이전트나 MCP가 일반 명령으로 실행하면 막힙니다. 의사 터미널(pty)을 붙여 실행하는 프로그램까지 막지는 못하니, 로그인 창은 직접 실행한 것만 허용하세요.
