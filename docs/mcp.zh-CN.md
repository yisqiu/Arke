# 使用 MCP 操作 Arke

1. 启动包含 MCP 的 Arke，进入 **设置 → 启动**，打开 **允许 AI 通过 MCP 操作 Arke**。开关默认关闭。
2. 在本机 AI 客户端添加一个 **stdio** 类型的 MCP 服务。启动程序填写这份 `arke.exe` 的完整路径，参数单独填写 `--mcp`。客户端和 Arke 要使用同一个 Windows 用户。
3. 连接后，可以对 AI 说：“在当前目录及子目录搜索‘会议纪要’，把选中的文件夹添加到收藏栏，显示名称改为‘常用资料’。”
4. 在设置中关闭开关，已连接客户端的后续操作也会被拒绝。

支持 `mcpServers` 格式的客户端可使用以下配置，将程序路径改成实际位置。

```json
{
  "mcpServers": {
    "arke": {
      "command": "D:\\网站备份\\RustDirectory\\dist\\Arke-MCP\\arke.exe",
      "args": ["--mcp"]
    }
  }
}
```

| 工具 | 操作 |
| --- | --- |
| `arke_instances`、`arke_state` | 查询已启用的进程、窗口、标签、面板和选中项。多个进程同时启用时，传入 `instance` 指定目标进程。 |
| `arke_open`、`arke_entries` | 跳转到目录，在新标签中打开，选择文件，分页读取当前面板已显示的条目。 |
| `arke_search` | 搜索当前目录及子目录或整台电脑，用 `arke_entries` 读取匹配结果和完成状态。 |
| `arke_favorites` | 列出、添加、移除收藏，修改文件或文件夹的收藏显示名。 |
| `arke_commands`、`arke_run` | 列举 Arke 的命令并执行。命令目录会标出会更改文件的动作。执行后可查看窗口、确认对话框和文件列表。 |
| `arke_screen`、`arke_pointer` | 获取窗口内容的 PNG 截图，使用 0 到 1 的窗口内相对坐标点击、双击、右键、拖动或滚动。 |
| `arke_key`、`arke_text` | 发送组合键，向获得焦点的输入框写入包含中文的文字。 |
| `arke_controls` | 在本进程的窗口及原生文件选择框中查看控件，按控件提供的能力执行点击、填值、选择、展开和折叠。 |

对普通窗口和弹出菜单，使用 `arke_state` 返回的 `id` 作为 `window`。对 Windows 原生对话框，调用 `arke_controls` 的 `windows` 操作获取 `hwnd`，再用 `inspect` 阅读控件树。执行控件操作时传回 `node` 和 `identity`，控件已变更时重新读取。

开关授予受信任的本机客户端与本窗口相同的文件操作能力，包括创建、移动和删除。文件操作沿用 Arke 的交互和确认设置。Arke 使用本机回环地址及随机凭据连接到已启用的实例。外部程序和系统安全桌面由 Windows 管理。
