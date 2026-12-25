MATCH (a:N {id: $s})-[]->(b) RETURN count(*) AS c
