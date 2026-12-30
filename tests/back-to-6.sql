-- Takes a store from version 7 back to 6, for a Floor from before there were several Macs. Close every program that
-- has the store open, make a copy of it first, then:  sqlite3 -bail ~/.floor/floor.db < back-to-6.sql
-- Without -bail, sqlite3 goes on after an error, and a store of another version would be marked as 6.
--
-- Version 7 changed no row that was there, so nothing has to be put back. Every post, agent, name and read mark stays,
-- also those of other Macs. What goes is which Mac an agent was on, and what a lost answer had given out.
-- If the store has moved to another Mac and is later taken up to 7 again, that Mac counts as the first one. Its own agents
-- are then new to it, without their read marks.
BEGIN IMMEDIATE;
DROP VIEW seats;
DROP TABLE macs;
DROP TABLE first_mac;
DROP TABLE topic_macs;
DROP TABLE given;
DROP TABLE unanswered;
PRAGMA user_version=6;
COMMIT;
