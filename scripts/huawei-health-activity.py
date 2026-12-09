"""读取华为运动健康导出中的每日步数和活动热量。"""

from collections import defaultdict
from datetime import date, datetime
import json
from pathlib import Path
import sys


def daily_details(directory):
    """以活动目标明细中的日期区间起点归档。"""
    entries = {}
    folder = directory / "Health detail data & description"
    for file in sorted(folder.glob("health detail data*.json")):
        raw = file.read_bytes()
        if b'"SPORT_GOAL_ACHIEVEMENT_DATA"' not in raw:
            continue
        for record in json.loads(raw):
            for sample in record["samplePoints"]:
                if sample["key"] != "SPORT_GOAL_ACHIEVEMENT_DATA":
                    continue
                zone = datetime.strptime(record["timeZone"], "%z").tzinfo
                day = datetime.fromtimestamp(sample["startTime"] / 1000, zone).date()
                value = json.loads(sample["value"])
                updated = record.get("modifiedTime", 0)
                totals = value["stepUserValue"], value["calorieUserValue"]
                if day not in entries or updated >= entries[day][0]:
                    entries[day] = updated, totals
    return {day: totals for day, (_, totals) in entries.items()}


def daily_statistics(directory):
    """从按日采样汇总取可定位日期的步数及热量。"""
    file = directory / "SportsHealth data & desciption" / "user health daily samplestat.xls"
    entries = defaultdict(set)
    if file.is_file():
        import xlrd

        sheet = xlrd.open_workbook(file).sheet_by_index(0)
        for index in range(1, sheet.nrows):
            generated, payload, _zone, metric_type = sheet.row_values(index)
            if str(metric_type) != "300002":
                continue
            day = date.fromisoformat(generated.split()[0])
            value = json.loads(payload)
            entries[day].add((value["stepUserValueStat"], value["calorieUserValueStat"]))
    return entries


def main(directory):
    totals = daily_details(directory)
    for day, candidates in daily_statistics(directory).items():
        if day in totals:
            continue
        if len(candidates) != 1:
            raise ValueError(f"{day} 有多条运动健康汇总，无法确定活动日期")
        totals[day] = next(iter(candidates))
    for day, (steps, calories) in totals.items():
        if any(type(value) is not int or value < 0 for value in (steps, calories)):
            raise ValueError(f"{day} 的步数或活动热量无效")
    return [[day.isoformat(), *totals[day]] for day in sorted(totals)]


if __name__ == "__main__":
    try:
        print(json.dumps(main(Path(sys.argv[1]))))
    except (ValueError, KeyError, OSError) as error:
        sys.exit(str(error))
