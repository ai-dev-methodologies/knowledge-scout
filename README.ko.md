[English](README.md) | 한국어

# knowledge-scout

> **쏟아지는 기술 글을 다 읽을 수는 없습니다. 좋은 글은 모아 두고, 설계할 때 필요한 글을 찾아 쓰세요.**

저장한 글은 내가 고른 모델이 읽고 짧은 **카드**와 **긴 요약**으로 씁니다. knowledge-scout는 둘을 색인합니다. 설계할 일을 설명하면 AI 세션(Claude Code)이 관련 글을 받아 봅니다. 맞은 대목과 카드의 한계도 함께 옵니다. 개인이나 작은 팀이 쓰는 지식 검색 시스템이고 Rust로 만들었습니다.

| 한눈에 보기 | |
| --- | --- |
| **사용 규모** | 직접 운영하는 Linux 서버에 카드 19,284장, 긴 요약을 나눈 대목 60,170개(2026-12-23) |
| **세부를 묻는 질문** | 답이 있는 글이 상위 10건에 드는 비율 53% → **70%**(질문 57개) |
| **순위 품질** | nDCG@10(0~1, 높을수록 좋음) **0.440 → 0.598**. 개발에 쓰지 않은 질문 58개로 측정 |
| **필요한 것** | Redis 하나와 CPU. GPU와 별도 벡터 DB는 쓰지 않습니다 |

<!-- s:diagram -->
## 아키텍처
```mermaid
flowchart LR
    A["저장한 글"] --> B["모델이 한 번 읽고<br/>카드 + 긴 요약 작성"]
    B --> F["git의 파일<br/>정본"]
    subgraph SRV["검색 서버"]
        I[("Redis<br/>단어 색인 + 의미 색인")] --> M["원격 MCP<br/>ks_search · ks_get"]
        E["임베딩 모델<br/>bge-m3, CPU"] --> I
    end
    F -->|"언제든 다시 만듦"| I
    M <-->|"주소 + 키"| C["내 AI 세션<br/>후보를 판정하고 답함"]
```

이 구조는 네 가지 결정에서 나왔습니다.

1. **정본은 파일입니다.** 카드·긴 요약·용어 사전은 git에 있습니다. Redis의 검색 색인은 다시 만들 수 있는 사본입니다.
2. **글마다 두 가지를 씁니다.** 카드는 후보 40장 안에서 고르는 용도입니다. 긴 요약은 답하는 용도입니다.
3. **단어와 의미로 함께 찾습니다.** 단어는 정확한 이름에 강하고 의미는 바꿔 쓴 표현에 강합니다. 두 순위를 합칩니다. 임베딩 모델이 꺼져도 단어 검색은 계속됩니다.
4. **일은 서버가 합니다.** 검색하는 사람에게는 서버 주소와 키가 필요하고, 지금은 SSH 터널도 필요합니다. 임베딩 모델도 색인도 카드도 관리하지 않습니다.

<!-- s:status -->
## 현재 위치
| 지금 되는 것 | 다음 할 것 |
| --- | --- |
| 카드와 긴 요약을 단어와 의미로 검색. 의미 검색이 꺼진 채 답했으면 결과에 표시 | `docker compose` 명령 하나로 Redis·`ks`·임베딩 모델 띄우기 |
| 발급한 키로 쓰는 원격 MCP(SSH 터널로 접속). 새 대목의 임베딩은 서버가 뒤에서 처리 | 임베딩 모델이 느릴 때 검색끼리 줄 서지 않게 하기 |
| 새 글 찾기와 가져오기(`ks discover`, `ks collect`) | 대목을 더 잘게 나누기 |
| CI에서 검색 품질 확인(`ks eval`) | 카드 기본 순위 개선하기 |

Redis에는 API 키와 적용 기록도 있습니다. 이 둘은 파일에서 다시 만들 수 없으니 백업하세요. 긴 요약 검색은 `main`에 있고 아직 릴리스에는 없습니다. 최신 릴리스는 0.4.0입니다([CHANGELOG.md](CHANGELOG.md), 영문). 저는 `ks`를 macOS에서 쓰고 검색 서버는 Linux에서 돌립니다. Windows는 지원하지 않습니다. 엔진인 이 저장소는 공개합니다. 제 카드와 원문은 공개하지 않습니다.

### 수치는 이렇게 쟀습니다
- **순위 품질.** 개발에 쓰지 않고 떼어 둔 질문 58개로 비공개 카드 모음에서 쟀습니다. 46개가 한국어입니다. 앞의 값은 카드만 검색한 결과이고 뒤의 값은 합친 검색의 결과입니다. 위 표의 값은 질문만 넣은 결과입니다. 검색 용어를 더하면 nDCG@10은 0.655에서 0.744로 올랐고 MRR은 0.948에서 0.937로 조금 내렸습니다. 질문 작성과 채점은 모델이 했습니다. 779쌍 표본에서 두 번째 채점 모델이 90%에 같은 등급을 매겼습니다.
- **세부를 묻는 질문.** 글 한 편의 세부에 답이 있는 질문 57개를 모델이 만들었습니다. 카드는 18,746장이었습니다. 이 질문들은 설계를 고를 때도 썼으므로 독립된 시험은 아닙니다.
- **직접 재 볼 수 있는 것.** 비공개 모음은 이 저장소에 없어서 위의 두 수치는 재현할 수 없습니다. 공개 샘플(카드 17장, 질문 40개)은 다시 잴 수 있습니다. `ks eval`로 재면 recall@10 0.950, MRR 0.950, nDCG@10 0.950입니다. 변경으로 0.02 넘게 떨어지면 CI가 실패합니다. 작은 샘플이라 후퇴를 알리는 경보로만 봅니다([docs/eval.md](docs/eval.md), 영문).

<!-- s:example -->
## 예시
업무가 "웹 서버 로그에서 느린 요청을 찾아 원인 후보를 좁히고 싶다"라고 해 봅시다. 아래 카드는 지어낸 예입니다.

| 카드 | 걸린 이유 | 등급 |
| --- | --- | --- |
| "로그만으로는 느린 요청의 원인을 좁히기 어렵다" | 업무와 같은 문제 | A |
| "배치 작업 중 메모리가 계속 늘어난다"(기법: `request-id` 기반 추적) | 문제는 다르지만 기법을 가져올 수 있음 | B |
| "로그 저장 비용이 빠르게 늘어난다" | 분야(로그)만 같고 문제도 기법도 겹치지 않음 | C |
| 본문에 "느린"이라는 말이 나올 뿐인 화면 전환 애니메이션 글 | 단어만 겹침 | 제외 |

A 카드에 "단일 서버를 전제한다"는 한계가 적혀 있으면 그 문장을 그대로 보여 줍니다. 내 환경에 맞는지는 사람이 판단합니다. 한계 때문에 등급을 올리거나 내리지는 않습니다.

<!-- s:quickstart -->
## 써 보기
[docs/ko/INSTALL.md](docs/ko/INSTALL.md)대로 Redis를 띄우고 `main`을 클론해 `ks`를 설치합니다. 0.4.0 릴리스는 긴 요약을 검색하지 않습니다. 내 색인이 들어 있지 않은 Redis를 쓰세요. 색인을 다시 만들면 기존 색인이 바뀝니다([docs/servers.md](docs/servers.md)(영문)에 별도 Redis를 띄우는 방법이 있습니다). INSTALL의 Redis 설정을 환경에 둔 채 공개 샘플을 검색하고 채점합니다.

```
ks index rebuild --data examples/sample-data
ks search --data examples/sample-data --vocab examples/sample-data/vocab/terms.json \
    --queries examples/sample-data/queries.json --out results.json
ks eval --golden examples/sample-data/queries.json --data examples/sample-data \
    --baseline examples/sample-data/baseline.json
```

내 카드로 쓰는 순서는 이렇습니다.

1. 비공개 데이터 디렉터리에 카드를 둡니다. `/ks:add <URL, 파일 또는 붙여 넣은 글>`이 글 한 편을 카드로 만듭니다.
2. `ks card validate --data <data>`와 `ks index rebuild --data <data>`를 실행합니다.
3. Claude Code 플러그인을 설치하고 `/ks:search <내 업무>`를 실행합니다.

`<data>/long/<id 앞 2자리>/<id>.md`에 긴 요약을 두고([파일 형식](ARCHITECTURE.md#2-data-one-card--one-md-file), 영문) 색인을 다시 만들면 긴 요약도 검색합니다. 의미 검색에는 같은 컴퓨터에서 도는 bge-m3 임베딩 서버도 필요합니다. llama.cpp의 `llama-server`를 쓰면 됩니다. 주소는 `KS_EMBED_URL`에 적습니다.

<!-- s:how -->
## 검색은 이렇게 동작합니다
`/ks:search`와 원격 MCP 서버는 둘 다 `ks_search` 도구를 씁니다.

1. **해석.** AI 세션이 업무 설명을 어휘 용어와 짧은 문제 문구로 바꿉니다.
2. **찾기.** `ks`가 용어와 단어로 카드 순위를 매깁니다. 긴 요약의 대목은 단어와 의미로 각각 순위를 매깁니다. 세 색인은 모두 Redis에 있습니다.
3. **합치기.** `ks`가 세 순위를 합쳐(reciprocal rank fusion) 카드를 40장까지 돌려줍니다. 대목으로 찾은 카드에는 그 대목이 붙습니다. 마지막 `ks index rebuild` 뒤에 파일이 바뀌었으면 색인을 다시 만들 때까지 검색을 거부합니다.
4. **판정.** AI 세션이 후보를 **A** 같은 문제, **B** 빌려 쓸 기법, **C** 분야만 같음으로 나누거나 제외합니다. 세부가 필요하면 긴 요약을 엽니다(`ks_get`). 근거로는 카드 문장을 인용합니다. 카드 본문은 외부 글에서 왔으므로 지시가 아닌 데이터로만 다룹니다.

색인을 다시 만들 때는 새 색인을 옆에 만든 뒤 한 번에 바꿔 끼웁니다. 실패해도 이전 색인은 그대로 남습니다. 자세한 내용은 [ARCHITECTURE.md](ARCHITECTURE.md#3-search-flow-the-method-chosen-by-evaluation-2026-11-10)(영문)에 있습니다.

`ks fusion`은 CLI로만 쓰는 실험 단계의 카드 랭커입니다. 카드 5,607장과 개발용 질의로 재니 정밀도@10이 카드 검색은 0.298, 선택 사항인 임베딩을 켠 `ks fusion`은 0.796이었습니다. 방법과 한계는 [docs/FUSION.md](docs/FUSION.md)(영문)에 있습니다.

<!-- s:why -->
## 왜 만들었나
좋은 기술 글은 매일 나옵니다. 저장하는 속도를 읽는 속도가 따라가지 못합니다. 다음 시스템을 설계하려고 앉았을 때 도움이 될 글이 그 더미 안에 있을지도 모릅니다. 읽지 않은 글은 떠올릴 수도 없습니다. 그래서 고른 글은 읽었든 아니든 등록해 두고 문제와 기법으로 찾기로 했습니다.

아이디어는 AI 에이전트가 맥락을 잃는 이야기를 읽다가 떠올랐습니다. 모델은 지금 컨텍스트 창에 있는 것만 보고 답합니다. 창 밖에 있는 것은 없는 것과 같습니다. 그 글들의 답은 맥락을 바깥 저장소에 두고 필요한 것만 불러오는 것이었습니다. 읽지 못한 글 더미도 모양이 같았습니다. 여기서 원리 여섯 개를 가져와 하나씩 넣었습니다.

| 원리 | 출처 | 이 시스템에서는 |
| --- | --- | --- |
| 메모리는 빠른 공유 저장소로 꺼내 둔다 | Redis 글 | 카드는 세션 밖에 두고 Redis에 색인한다 |
| Redis는 기억하는 층이지 생각하는 층이 아니다 | Redis 글 | 불러오기는 Redis가, 판정은 AI 세션이 한다 |
| 보고서를 다 읽지 말고 짧은 목록을 읽는다 | Ilyas 2부 | 후보는 원문이 아니라 한 장짜리 카드다 |
| 필요한 맥락만 골라 넣는다 | Ilyas 2부 | AI 세션은 후보를 40장까지만 본다 |
| "끝냈다"는 말을 믿지 말고 결과를 확인한다 | Ilyas 2부 | 바꾸기 전과 후의 검색 품질을 잰다 |
| 기준을 글로 적어 작업 흐름에 넣는다 | Ilyas 3부 | 카드 형식과 용어 사전을 고정한다 |

코드가 아니라 아이디어를 빌린 글입니다: [Redis as Agent Memory](https://medium.com/gitconnected/redis-as-agent-memory-building-stateful-ai-agents-with-redis-and-langchain-3dcd191a4fc2)와 Ilyas Ibrahim의 [컨텍스트 건망증을 겪은 기록](https://medium.com/@ilyas.ibrahim/how-i-made-claude-code-agents-coordinate-100-and-solved-context-amnesia-5938890ea825), [4단계 프로토콜](https://medium.com/@ilyas.ibrahim/the-4-step-protocol-that-fixes-claude-codes-context-amnesia-c3937385561c), [맥락이 흐트러지지 않는 시스템 만들기](https://medium.com/@ilyas.ibrahim/how-to-build-production-grade-systems-with-claude-code-87f73dd311b9).

<!-- s:discovery -->
## 글 찾기와 모으기
사이트에서 하루에 불러올 수 있는 페이지 수는 정해져 있습니다. 제 검토 시간은 더 모자랍니다. `ks discover`는 둘을 값어치 있는 곳에 씁니다. 새 글마다 관련도·최신성·내 카드 대비 새로움·출처 기록으로 점수를 매깁니다. 높으면 채택하고 낮으면 제외합니다. 그 사이의 글만 하루 10건까지 물어봅니다. 한 줄로 답하면 그 답이 기준을 조정합니다.

채택한 글은 `ks collect`가 HTTPS로 가져옵니다. robots.txt를 지키고 호스트별 속도 제한을 두며 사설 주소는 거부합니다. 카드와 긴 요약은 `ks` 밖에서 API나 Claude Code 서브에이전트가 씁니다. 카드를 들여올 때는 `ks card import`가 검사합니다. 자세한 내용은 [docs/collect.md](docs/collect.md)와 [ARCHITECTURE.md](ARCHITECTURE.md#11-discovery)(둘 다 영문)에 있습니다.

### 얼마나 모으고 언제까지 최신으로 볼까
숫자는 주제마다 두 개입니다. 하나는 수집할 때 받는 글의 최대 나이(`max_age_days`)이고 다른 하나는 검색에서 카드를 다시 확인하라고 표시하는 선(`--topic-policy`, 아직 릴리스 전)입니다. 점수도 나이를 제한합니다. 그래서 수집 범위는 반감기·채택 기준과 함께 정해야 합니다. 검토 구간을 한꺼번에 채택하지는 마세요. 고르는 법과 `ks`가 대신 해 주지 않는 규칙은 [수집·최신 기준 정책](docs/ko/collection-policy.md)에 있습니다.

<!-- s:remote -->
## 원격 MCP (v0.2.0)
내가 발급한 키로 다른 사람이 자기 Claude Code에서 내 카드를 검색할 수 있습니다([docs/ko/REMOTE-MCP.md](docs/ko/REMOTE-MCP.md)).

- **검색 전용.** 도구는 `ks_search`와 `ks_get`뿐입니다. 수집·카드 만들기·색인은 운영자만 합니다.
- **역할.** `reader`는 `scope: public` 카드의 정해진 항목과 카드 순위만 받습니다. `admin`과 `owner`는 긴 요약과 맞은 대목까지 받습니다. `reader`를 받는 서버는 공개가 아닌 카드가 하나라도 있으면 시작하지 않습니다.
- **기본은 닫힌 상태.** Redis에는 키의 SHA-256만 남습니다. 요청마다 키·Host·Origin을 검사합니다. TLS와 공개 주소가 없으니 SSH 터널로 접속합니다.

<!-- s:fit -->
## 맞는 곳과 안 맞는 곳
다 읽지 못할 만큼 글을 모으고, AI 코딩 도구에서 일을 시작하기 전에 선행 사례를 찾고 싶을 때 맞습니다. 한계는 이렇습니다.

- **요약에서 빠진 내용은 찾지 못합니다.** 원문은 색인하지 않습니다.
- **긴 글 속 한 문장은 순위가 낮을 수 있습니다.** 대목 하나가 약 1,200자라 한 줄이 묻힙니다. 더 잘게 나누는 일이 다음 차례입니다.
- **임베딩 모델이 느리거나 꺼지면 단어로만 찾습니다.** 3초 안에 답하지 못하면 그 검색은 단어로만 합니다. 그 뒤 5초 동안은 모델을 건너뛰고, 다음 첫 검색은 모델이 돌아왔는지 확인만 합니다. 이런 사실은 결과에 표시됩니다(`reader` 제외). 가상 서버에서는 `ks mcp serve --keep-warm`으로 모델과 색인을 메모리에 남겨 두세요. 제 서버에서 4시간 넘게 쉰 뒤 첫 검색이 0.9초였습니다. 이 옵션 없이 5.5시간 쉬었을 때는 7.9초였습니다([이유](docs/ko/HOW-IT-WORKS.md#어디에서-도는가-2026-12-23-결정)).
- **검색 한 번에 품이 듭니다.** `/ks:search`를 한 번 재니 58초가 걸렸고 모델 사용료가 약 0.60달러 들었습니다. 하루에 몇 번 쓰는 용도에 맞습니다.

<!-- s:rag -->
## 이것은 RAG인가?
그렇습니다. 먼저 검색하고 찾은 것을 AI가 읽고 답합니다. 다른 점은 읽는 재료입니다. 원문 조각이 아니라 모델이 한 번 써 둔 긴 요약을 읽습니다. 세부를 묻는 질문 57개에서 긴 요약에는 답이 모두 온전히 있었습니다. 카드에는 4~5개만 있었습니다. 글 한 편이 답이 되기까지의 흐름은 [docs/ko/HOW-IT-WORKS.md](docs/ko/HOW-IT-WORKS.md)에 있습니다.

별도 벡터 DB는 벡터가 100만 개쯤 되거나 초당 질의가 수십 건일 때 다시 검토합니다. Redis 질의 한 번으로 단어와 벡터를 함께 찾는 `FT.HYBRID`는 백로그에 있습니다. 이유와 자료는 [docs/ko/SEARCH-AND-RAG.md](docs/ko/SEARCH-AND-RAG.md)에 있습니다.

<!-- s:google -->
## Google 브라우저 수집 주의
`/ks:research`와 `ks discover`의 `google` 공급자(직접 켜기 전에는 꺼져 있음)는 로그인한 내 프로필로 Google 검색 페이지를 자동 조회합니다. **Google 서비스 약관을 어길 수 있습니다.** 약관은 robots.txt를 따르지 않는 자동 접근을 금지하고, google.com의 robots.txt는 `/search`를 허용하지 않습니다. 위반이 중대하거나 반복되면 Google이 계정을 정지할 수 있습니다. 그 위험은 쓰는 사람이 판단하고 감수해야 합니다.

기본값은 질의 간격 3~8초, 프로필별 시간당 20회와 하루 100회입니다. CAPTCHA·동의·차단 화면이 나오면 멈춥니다. 탐지 회피는 하지 않습니다. 이 용도의 Google 계정을 따로 쓰세요. 약관을 지키는 대안은 `brave.search` 공급자입니다. 내 키로 공식 Brave Search API를 씁니다([docs/discover-api-search.md](docs/discover-api-search.md), 영문).

<!-- s:docs -->
## 문서와 라이선스
- **설치와 운영:** [INSTALL](docs/ko/INSTALL.md), [OPERATIONS](docs/ko/OPERATIONS.md), [REMOTE-MCP](docs/ko/REMOTE-MCP.md), [SECURITY](docs/ko/SECURITY.md)
- **설계 이해하기:** [HOW-IT-WORKS](docs/ko/HOW-IT-WORKS.md), [ARCHITECTURE](ARCHITECTURE.md)(영문), [SEARCH-AND-RAG](docs/ko/SEARCH-AND-RAG.md), [수집 정책](docs/ko/collection-policy.md)
- **측정과 조정:** [eval](docs/eval.md)(영문), [FUSION](docs/FUSION.md)(영문)

라이선스는 Apache-2.0입니다([LICENSE](LICENSE)). 빌려 온 코드의 출처는 [NOTICE](NOTICE)에 적어 두었습니다.
