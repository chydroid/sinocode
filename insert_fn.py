import os

filepath = r'e:\develop\cncoder\crates\cncoder-core\src\agent.rs'
with open(filepath, 'r', encoding='utf-8') as f:
    lines = f.readlines()

insert_idx = 8725

new_lines = [
    '',
    '    /// Parse MiniMax generic XML format tool calls',
    '    fn parse_minimax_generic_format(text: &str) -> Option<ToolCallRecovery> {',
]
# ... more lines will be added

result = lines[:insert_idx] + [line + '\n' for line in new_lines] + lines[insert_idx:]

with open(filepath, 'w', encoding='utf-8') as f:
    f.writelines(result)

print(f'Inserted {len(new_lines)} lines. Total: {len(result)}')
