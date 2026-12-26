# 打包保护清单（PACKAGE_MANIFEST.md5）

2026-12-03 建立。`packaging/` 下**所有打包输入文件**的 MD5（不含 `out/` 成品），
共 107 个文件、约 99.7 MB。当前对应 1.0.0（rime.dll=`53ede04b`：三方案
标准98五笔/拼音/英文 + Ctrl+Shift+M 切换、伪方案 wb_spelling 过滤；1.0.0 的
方案选单空白修复已含；candhost64.exe=`b53e140a`、weasel_gpu64.dll=`7bff730b`、
weasel_gpu.dll=`a7b18b76`：ResizeBuffers 前置释放修复沿用 1.0.0）；
1.0.0 及更早正式包见 out/ 与回退点。

## 用途
- 出包前 / 改动后自检：任何文件被误删、误改、漂移，一条命令即可发现。
- **不要删除或移动清单里的任何文件**；确需变更时，改完重新生成清单。

## 自检（在 packaging/ 目录下）
    md5sum -c PACKAGE_MANIFEST.md5
全部 `OK` 才能出包；出现 `FAILED` / `No such file` 立即停止，先恢复文件。

## 重新生成（仅在对打包素材做了有意的变更之后）
    cd packaging
    find . -type f ! -path "./out/*" ! -name "PACKAGE_MANIFEST.md5" ! -name "PACKAGE_MANIFEST_README.md" -print0 | sort -z | xargs -0 md5sum > PACKAGE_MANIFEST.md5

## 产物类文件（随每次编译更新，哈希会变，属正常）
rime.dll / weaselx64_rs.dll / weasel_rs32.dll / candhost64.exe / weasel_gpu64.dll /
weasel_core.dll —— 这几个与 `CORE_FILES.md5` 同源，出包前同步后需重生成本清单。
