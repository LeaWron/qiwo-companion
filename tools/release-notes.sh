#!/usr/bin/env bash
#
# 从两个发布 tag 之间的提交生成发布说明，写到标准输出。
#
#   tools/release-notes.sh win-v0.2.5
#
# 起因：发布说明一直是一句写死的
#   「自动发布自 qiwo-win@<sha>。安装后可通过内置「检查新版本」自动更新。」
# ——用户从里面看不出这版改了什么，不如不写。
#
# 上游 weasel 的 extract_changelog.ps1 走的是另一条路：人手维护 CHANGELOG.md
# 并给每个 tag 打 <a name="..."></a> 锚点，对不上就让构建失败。那套要求每次
# 发布前先写文档，且它的锚点是 weasel 自己的版本号，配不上 win-v* 这种带端
# 前缀的 tag。
#
# 这里改为从提交自动生成。前提是提交遵循约定式提交——实测最近 60 个提交
# 100% 符合，所以能可靠地分类。
#
# 刻意不列 ci / chore / test / docs / build / style：那些是给我们自己看的，
# 对用户是噪音。但如果过滤后一条都不剩，就退回列出全部提交——宁可啰嗦，
# 也不要发一份空的说明。

set -euo pipefail

TAG="${1:?用法: release-notes.sh <tag>}"
REPO_SLUG="${2:-}"   # 可选，形如 LeaWron/qiwo-win，用于生成对比链接

# TAG 必须真的存在。CI 里它一定在（工作流就是被这个 tag 推起来的），但本地
# 试跑或浅克隆时可能没有——那时 git log "$TAG" 会喷一串错误再产出垃圾说明。
if ! git rev-parse --verify --quiet "${TAG}^{commit}" >/dev/null; then
  echo "release-notes: tag ${TAG} 不存在，改用 HEAD 生成" >&2
  TAG_REV="HEAD"
else
  TAG_REV="$TAG"
fi

# 同一端的上一个 tag。tag 形如 <端>-v<版本>，按版本序而不是时间序取——
# 补发旧版本时时间序会给出错误的基线。
prefix="${TAG%%v*}"
if [ "$prefix" = "$TAG" ]; then
  prefix=""
fi
# 取「版本序上紧邻且低于 TAG」的那个，而不是「除 TAG 外最高的那个」——
# 后者在给旧 tag 补生成说明时会把范围搞反（win-v0.2.5..win-v0.2.0）。
prev="$(git tag -l "${prefix}v*" --sort=-v:refname |
        awk -v t="$TAG" 'found { print; exit } $0 == t { found = 1 }' || true)"
# TAG 还没打（本地试跑）时上面找不到锚点，prev 会是空，范围退成全历史——
# 预览出来的是建仓以来的所有改动，跟即将发布的这版对不上（companion 0.1.5
# 预览时冒出了 26 条，实际 10 条）。这时取现存最高的那个 tag 当基线。
if [ -z "$prev" ] && [ "$TAG_REV" = "HEAD" ]; then
  prev="$(git tag -l "${prefix}v*" --sort=-v:refname | head -n 1)"
fi

if [ -n "$prev" ]; then
  range="${prev}..${TAG_REV}"
else
  # 首个发布：没有基线可比，取全部历史
  range="$TAG_REV"
fi

# fork 仓里的 master 是纯上游镜像（qiwo-android 的就是 fcitx5-android），不含
# 任何 Qiwo 改动，它可达的提交不该出现在说明里。android-v0.2.2 第一次发布时
# 上一个 tag 不在仓里，范围退成了全历史，上游两千多条提交全倒了进去（2029 行）
# ——正是这个脚本要消灭的那种没营养的说明，换了个形态。
# win/lin/mac 没有 master 分支，这里为空，行为不变。
# 用字符串而不是数组：macOS runner 的 bash 是 3.2，set -u 下展开空数组会报错。
exclude=""
if git rev-parse --verify --quiet "origin/master^{commit}" >/dev/null; then
  exclude="^origin/master"
fi

breaking=""
feat=""
fix=""
perf=""
other=""
count=0

# 按  读整条记录，而不是按行 read——提交正文自带换行，按行读会把正文
# 拆成一条条「改动」混进发布说明里。 分隔主题与正文。
while IFS=$'' read -r -d $'' subject body; do
  # git 在每条记录之间还会补一个换行，落在下一条主题的头上
  subject="${subject#$'
'}"
  [ -n "$subject" ] || continue
  count=$((count + 1))

  # type(scope)!: 描述 —— 纯参数展开，不走 sed，省得为转义反复调试
  case "$subject" in
    *:*) head="${subject%%:*}"; desc="${subject#*:}"; desc="${desc# }" ;;
    *)   head=""; desc="$subject" ;;
  esac
  case "$head" in
    *'('*')'*) scope="${head#*(}"; scope="${scope%%)*}"; type="${head%%(*}" ;;
    *)         scope=""; type="$head" ;;
  esac
  type="${type%!}"

  if [ -n "$scope" ]; then
    line="- **${scope}**：${desc}"
  else
    line="- ${desc}"
  fi

  # 不兼容变更单独成节，不论是什么 type——用户最需要先看到它
  case "$subject" in
    *'!:'*) is_breaking=1 ;;
    *) is_breaking=0 ;;
  esac
  case "$body" in
    *'BREAKING CHANGE'*) is_breaking=1 ;;
  esac

  if [ "$is_breaking" = "1" ]; then
    breaking="${breaking}${line}"$'\n'
    continue
  fi

  case "$type" in
    feat) feat="${feat}${line}"$'\n' ;;
    fix)  fix="${fix}${line}"$'\n' ;;
    perf) perf="${perf}${line}"$'\n' ;;
    ci|chore|test|docs|build|style|refactor) ;;   # 内部改动，不进发布说明
    *)    other="${other}${line}"$'\n' ;;
  esac
done < <(git log --no-merges --format="%s%x1f%b%x1e" "$range" $exclude)

body_out=""

# 直接往 body_out 追加，不用 $(...)——命令替换会吃掉尾部换行，分节之间就粘
# 成了一坨（「…qiwo-rime-data### 新增」）。
add_section() {
  local title="$1" content="$2"
  [ -n "$content" ] || return 0
  body_out="${body_out}### ${title}"$'

'"${content}"$'
'
}

add_section '不兼容变更' "$breaking"
add_section '新增' "$feat"
add_section '修复' "$fix"
add_section '性能' "$perf"
add_section '其他' "$other"

if [ -z "$body_out" ]; then
  # 过滤后什么都不剩（比如这一版只有 CI 与构建改动）。发一份空说明毫无意义，
  # 退回列出全部提交主题。
  body_out="### 本次改动"$'\n\n'"$(git log --no-merges --format='- %s' "$range" $exclude)"$'\n'
fi

printf '%s\n' "$body_out"

# 页脚：提交数与对比链接，方便想看细节的人一键跳转
footer="共 ${count} 个提交"
if [ -n "$prev" ] && [ -n "$REPO_SLUG" ]; then
  footer="${footer} · [${prev}...${TAG}](https://github.com/${REPO_SLUG}/compare/${prev}...${TAG})"
elif [ -n "$prev" ]; then
  footer="${footer}（${prev} → ${TAG}）"
fi
printf '\n---\n\n%s\n' "$footer"
