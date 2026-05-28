#!/usr/bin/env python3
import re
import sys
from datetime import datetime
from pathlib import Path
from collections import defaultdict

def parse_log_file(log_path):
    results = {}
    current_case = None
    
    with open(log_path, 'r', encoding='utf-8', errors='ignore') as f:
        content = f.read()
    
    lines = content.split('\n')
    
    for line in lines:
        if 'RUN LTP CASE' in line:
            match = re.search(r'RUN LTP CASE\s+(\S+)', line)
            if match:
                current_case = match.group(1)
                results[current_case] = {'passed': 0, 'failed': 0, 'broken': 0, 'skipped': 0, 'warnings': 0}
        
        if current_case and 'Summary:' in line:
            pass
        
        if current_case:
            if re.match(r'^\s*passed\s+\d+', line):
                match = re.search(r'passed\s+(\d+)', line)
                if match:
                    results[current_case]['passed'] = int(match.group(1))
            elif re.match(r'^\s*failed\s+\d+', line):
                match = re.search(r'failed\s+(\d+)', line)
                if match:
                    results[current_case]['failed'] = int(match.group(1))
            elif re.match(r'^\s*broken\s+\d+', line):
                match = re.search(r'broken\s+(\d+)', line)
                if match:
                    results[current_case]['broken'] = int(match.group(1))
            elif re.match(r'^\s*skipped\s+\d+', line):
                match = re.search(r'skipped\s+(\d+)', line)
                if match:
                    results[current_case]['skipped'] = int(match.group(1))
            elif re.match(r'^\s*warnings\s+\d+', line):
                match = re.search(r'warnings\s+(\d+)', line)
                if match:
                    results[current_case]['warnings'] = int(match.group(1))
    
    return results

def get_failed_cases(results):
    return {case: data for case, data in results.items() if data['failed'] > 0}

def extract_tfail_details(log_path):
    details = defaultdict(list)
    current_case = None
    
    with open(log_path, 'r', encoding='utf-8', errors='ignore') as f:
        for line in f:
            if 'RUN LTP CASE' in line:
                match = re.search(r'RUN LTP CASE\s+(\S+)', line)
                if match:
                    current_case = match.group(1)
            
            if current_case and 'TFAIL' in line:
                clean_line = re.sub(r'\x1b\[[0-9;]*m', '', line)
                match = re.search(r'TFAIL:\s*(.+)', clean_line)
                if match:
                    details[current_case].append(match.group(1).strip())
    
    return details

def main():
    script_dir = Path(__file__).parent
    rv_log = script_dir / 'rv.log'
    la_log = script_dir / 'la.log'
    
    print(f"解析 rv.log...")
    rv_results = parse_log_file(rv_log)
    rv_failed = get_failed_cases(rv_results)
    rv_tfail_details = extract_tfail_details(rv_log)
    
    print(f"解析 la.log...")
    la_results = parse_log_file(la_log)
    la_failed = get_failed_cases(la_results)
    la_tfail_details = extract_tfail_details(la_log)
    
    timestamp = datetime.now().strftime('%Y%m%d_%H%M%S')
    report_file = script_dir / f'test_report_{timestamp}.txt'
    
    with open(report_file, 'w', encoding='utf-8') as f:
        f.write(f"OS Kernel Test Report - {datetime.now().strftime('%Y-%m-%d %H:%M:%S')}\n")
        f.write("=" * 80 + "\n\n")
        
        f.write("总体统计:\n")
        f.write("-" * 40 + "\n")
        f.write(f"riscv64 (rv):\n")
        f.write(f"  总测试数: {len(rv_results)}\n")
        f.write(f"  通过: {len(rv_results) - len(rv_failed)}\n")
        f.write(f"  失败: {len(rv_failed)}\n")
        
        f.write(f"\nloongarch64 (la):\n")
        f.write(f"  总测试数: {len(la_results)}\n")
        f.write(f"  通过: {len(la_results) - len(la_failed)}\n")
        f.write(f"  失败: {len(la_failed)}\n")
        
        rv_failed_set = set(rv_failed.keys())
        la_failed_set = set(la_failed.keys())
        
        common_failed = rv_failed_set & la_failed_set
        rv_only_failed = rv_failed_set - la_failed_set
        la_only_failed = la_failed_set - rv_failed_set
        
        f.write("\n\n失败情况对比:\n")
        f.write("-" * 40 + "\n")
        f.write(f"rv 和 la 共同失败: {len(common_failed)} 个\n")
        f.write(f"仅 rv 失败: {len(rv_only_failed)} 个\n")
        f.write(f"仅 la 失败: {len(la_only_failed)} 个\n")
        
        f.write("\n\n" + "=" * 80 + "\n")
        f.write("共同失败的测试用例详情:\n")
        f.write("=" * 80 + "\n")
        
        for case in sorted(common_failed):
            f.write(f"\n{case}:\n")
            f.write(f"  rv: failed={rv_failed[case]['failed']}, passed={rv_failed[case]['passed']}\n")
            f.write(f"  la: failed={la_failed[case]['failed']}, passed={la_failed[case]['passed']}\n")
            
            if case in rv_tfail_details:
                f.write(f"  rv TFAIL 详情:\n")
                for detail in rv_tfail_details[case][:5]:
                    f.write(f"    - {detail}\n")
                if len(rv_tfail_details[case]) > 5:
                    f.write(f"    ... 共 {len(rv_tfail_details[case])} 条失败信息\n")
            
            if case in la_tfail_details:
                f.write(f"  la TFAIL 详情:\n")
                for detail in la_tfail_details[case][:5]:
                    f.write(f"    - {detail}\n")
                if len(la_tfail_details[case]) > 5:
                    f.write(f"    ... 共 {len(la_tfail_details[case])} 条失败信息\n")
        
        if rv_only_failed:
            f.write("\n\n" + "=" * 80 + "\n")
            f.write("仅 riscv64 失败的测试用例:\n")
            f.write("=" * 80 + "\n")
            
            for case in sorted(rv_only_failed):
                f.write(f"\n{case}:\n")
                f.write(f"  failed={rv_failed[case]['failed']}, passed={rv_failed[case]['passed']}\n")
                
                if case in rv_tfail_details:
                    f.write(f"  TFAIL 详情:\n")
                    for detail in rv_tfail_details[case][:5]:
                        f.write(f"    - {detail}\n")
                    if len(rv_tfail_details[case]) > 5:
                        f.write(f"    ... 共 {len(rv_tfail_details[case])} 条失败信息\n")
        
        if la_only_failed:
            f.write("\n\n" + "=" * 80 + "\n")
            f.write("仅 loongarch64 失败的测试用例:\n")
            f.write("=" * 80 + "\n")
            
            for case in sorted(la_only_failed):
                f.write(f"\n{case}:\n")
                f.write(f"  failed={la_failed[case]['failed']}, passed={la_failed[case]['passed']}\n")
                
                if case in la_tfail_details:
                    f.write(f"  TFAIL 详情:\n")
                    for detail in la_tfail_details[case][:5]:
                        f.write(f"    - {detail}\n")
                    if len(la_tfail_details[case]) > 5:
                        f.write(f"    ... 共 {len(la_tfail_details[case])} 条失败信息\n")
        
        f.write("\n\n" + "=" * 80 + "\n")
        f.write("按失败类型分类:\n")
        f.write("=" * 80 + "\n")
        
        def categorize_failures(tfail_details):
            categories = defaultdict(list)
            for case, details in tfail_details.items():
                for detail in details:
                    detail_lower = detail.lower()
                    if 'esrch' in detail_lower:
                        categories['ESRCH错误'].append(case)
                    elif 'einval' in detail_lower:
                        categories['EINVAL错误'].append(case)
                    elif 'eacces' in detail_lower or 'eperm' in detail_lower:
                        categories['权限错误(EACCES/EPERM)'].append(case)
                    elif 'succeeded unexpectedly' in detail_lower:
                        categories['意外成功'].append(case)
                    elif 'sigsegv' in detail_lower or 'signal' in detail_lower:
                        categories['信号处理问题'].append(case)
                    elif 'shm' in detail_lower or 'shmat' in detail_lower or 'shmctl' in detail_lower:
                        categories['共享内存问题'].append(case)
                    elif 'pipe' in detail_lower:
                        categories['管道问题'].append(case)
                    elif 'socket' in detail_lower:
                        categories['socket问题'].append(case)
                    elif 'fcntl' in detail_lower:
                        categories['fcntl问题'].append(case)
                    else:
                        categories['其他'].append(case)
            return categories
        
        f.write("\n\nriscv64 失败类型分类:\n")
        rv_categories = categorize_failures(rv_tfail_details)
        for category, cases in sorted(rv_categories.items()):
            f.write(f"\n{category}: {len(set(cases))} 个测试\n")
            for case in sorted(set(cases))[:10]:
                f.write(f"  - {case}\n")
            if len(set(cases)) > 10:
                f.write(f"  ... 共 {len(set(cases))} 个\n")
        
        f.write("\n\nloongarch64 失败类型分类:\n")
        la_categories = categorize_failures(la_tfail_details)
        for category, cases in sorted(la_categories.items()):
            f.write(f"\n{category}: {len(set(cases))} 个测试\n")
            for case in sorted(set(cases))[:10]:
                f.write(f"  - {case}\n")
            if len(set(cases)) > 10:
                f.write(f"  ... 共 {len(set(cases))} 个\n")
    
    print(f"报告已生成: {report_file}")
    print(f"\n总体统计:")
    print(f"  rv: 总数 {len(rv_results)}, 失败 {len(rv_failed)}")
    print(f"  la: 总数 {len(la_results)}, 失败 {len(la_failed)}")
    print(f"  共同失败: {len(common_failed)}")
    print(f"  仅 rv 失败: {len(rv_only_failed)}")
    print(f"  仅 la 失败: {len(la_only_failed)}")

if __name__ == '__main__':
    main()