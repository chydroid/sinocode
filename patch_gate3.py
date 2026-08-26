import sys

filepath = sys.argv[1]
with open(filepath, 'r', encoding='utf-8') as f:
    lines = f.readlines()

# Step 2: Add call to parse_minimax_generic_format
for i, line in enumerate(lines):
    if 'parse_dsml_tool_call_format' in line and 'recovered.extend' in ''.join(lines[max(0,i-3):i+3]):
        print(f'Found DSML call at line {i+1}')
        # Find the end of this block (look for the closing brace or next section)
        end_idx = i
        for j in range(i, min(i+10, len(lines))):
            if lines[j].strip() == '}' and 'if recovered.is_empty()' in lines[j-1]:
                end_idx = j
                break
        
        print(f'Insert after line {end_idx+1}')
        
        # Insert new format4 parsing step
        new_code = [
            '',
            '        // format4: MiniMax generic XML format',
            '        if recovered.is_empty() {',
            '            if let Some(recovery) = Self::parse_minimax_generic_format(&cleaned_content) {',
            '                recovered.extend(recovery.calls);',
            '                cleaned_content = recovery.cleaned_text;',
            '            }',
            '        }',
        ]
        
        for k, code_line in enumerate(reversed(new_code)):
            lines.insert(end_idx + 1, code_line + '\n')
        
        print(f'Added format4 parsing call')
        break

# Write back
with open(filepath, 'w', encoding='utf-8') as f:
    f.writelines(lines)

print('Step 2 complete!')
