import os

# Read agent.rs
filepath = r'e:\develop\cncoder\crates\cncoder-core\src\agent.rs'
with open(filepath, 'r', encoding='utf-8') as f:
    lines = f.readlines()

# Step 1: Find and add the new parser call in recover_text_wrapped_tool_call
# Look for the line after DSML format parsing
for i, line in enumerate(lines):
    if 'if recovered.is_empty()' in line and i > 8520 and i < 8540:
        print(f'Found target at line {i+1}: {line.rstrip()}')
        
        # Insert new format4 parsing step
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
        
        result = lines[:i] + [l + '\n' for l in new_code] + lines[i:]
        
        with open(filepath, 'w', encoding='utf-8') as f:
            f.writelines(result)
        
        print(f'Successfully added format4 parsing call!')
        print(f'Total lines: {len(result)}')
        break
else:
    print('Could not find target line!')
