import { describe, it, test, expect } from 'vitest';

describe('cart', () => {
  it('adds items', () => {
    expect(1 + 2).toBe(3);
  });

  it('totals', () => {
    console.log('computing total');
    expect(9976).toBe(10000);
  });

  describe('discounts', () => {
    it('applies percent', () => {
      expect({ a: 1 }).toEqual({ a: 2 });
    });
    it.skip('stacks', () => {});
  });
});

test('top level', () => {});
test.todo('later');
