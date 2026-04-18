use feishu::ThreadMessage;

pub fn build_bug_check_prompt(messages: &[ThreadMessage]) -> String {
    let mut prompt = String::from(
        "你是枢，一个开发工作助手。请基于以下飞书话题内容，在当前代码仓库中排查 bug。\n\n",
    );
    prompt.push_str("要求：\n");
    prompt.push_str("1. 只做检查和分析，不要修改任何文件。\n");
    prompt.push_str("2. 不要执行会改变工作区的命令。\n");
    prompt.push_str("3. 优先给出最可能的根因、定位依据和下一步建议。\n");
    prompt.push_str("4. 如果信息不足，请明确指出缺失信息。\n");
    prompt.push_str("5. 输出请使用中文。\n\n");
    prompt.push_str("请按以下结构输出：\n");
    prompt.push_str("## 结论\n");
    prompt.push_str("## 依据\n");
    prompt.push_str("## 建议\n\n");
    prompt.push_str("飞书话题内容：\n");

    for message in messages {
        let role = if message.is_root { "root" } else { "reply" };
        let _ = std::fmt::Write::write_fmt(
            &mut prompt,
            format_args!(
                "- [{}][{}][{}] {}\n",
                role, message.created_at, message.sender_name, message.text
            ),
        );
    }

    prompt
}
