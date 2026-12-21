import random

r = random.Random(2025)
regions = ["North", "South", "East", "West", "Central"]
products = ["widget", "gadget", "gizmo", "doohickey"]
with open("sales.csv", "w") as f:
    f.write("order_id,region,product,year,order_date,amount\n")
    for i in range(1, 2001):
        y = r.choice([2023, 2024, 2025])
        f.write(f"{i},{r.choice(regions)},{r.choice(products)},{y},{y}-{r.randint(1, 12):02d}-{r.randint(1, 28):02d},{r.randint(500, 250000) / 100:.2f}\n")
