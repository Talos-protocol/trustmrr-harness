def total(items, discount=0):
    """items: (price, quantity) pairs. discount: a percentage, 0 to 100."""
    subtotal = sum(price * quantity for price, quantity in items)
    return subtotal - discount


def cheapest(items):
    return min(price for price, _ in items)
