import os

filepath = r'e:\develop\cncoder\crates\cncoder-core\src\agent.rs'
with open(filepath, 'r', encoding='utf-8') as f:
    lines = f.readlines()

# Find the line after DSML format parsing (around line 8531)
# We need to insert a new format4 parsing step
# Look for the closing brace of format3 and the check for recovered.is_empty()
for i, line in enumerate(lines):
    if 'if recovered.is_empty()' in line and i > 8530 and i < 8540:
        print(f'Found target at line {i+1}: {line.rstrip()}')
        # Insert after this line
        insert_line = i
        break
else:
    print('Could not find target line!')
    exit(1)

# New code to insert
new_code = [
    '',
    '        // 格式4: MiniMax 通用 XML 格式 <minimax:tool_call>...</minimax:tool_call>',
    '        if recovered.is_empty() {',
    '            if let Some(recovery) = Self::parse_minimax_generic_format(&cleaned_content) {',
    '                recovered.extend(recovery.calls);',
    '                cleaned_content = recovery.cleaned_text;',
    '            }',
    '        }',
]

# Insert the new code
result = lines[:insert_line] + [l + '\n' for l in new_code] + lines[insert_line:]

with open(filepath, 'w', encoding='utf-8') as f:
    f.writelines(result)

print(f'Step 1 complete. Inserted {len(new_code)} lines at line {insert_line+1}.')
print(f'Total lines: {len(result)}')
